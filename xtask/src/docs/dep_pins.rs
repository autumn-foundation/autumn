//! Dependency-pin gate: a third-party crate the reader-facing docs tell a
//! reader to add must be pinned to the release line the framework builds
//! against.
//!
//! An app shares types with `autumn_web` through the crates both depend on.
//! A pin on another line gives the app a second copy of the crate, and the
//! two copies' traits are unrelated. `#[derive(Validate)]` from
//! `validator = "0.20"` compiles, and then `ChangesetForm<T>` fails with
//! `E0599: the method into_changeset exists … but its trait bounds were not
//! satisfied`, because autumn-web implements `IntoChangeset` for 0.21's
//! `Validate`. Nothing in that message names the pin. The same holds for
//! `maud` (`Markup` as a response), `serde`, `diesel` and every other crate
//! whose types cross the framework boundary.
//!
//! `scripts/check-docs-versions.sh` gates the `autumn-*` pins and leaves
//! third-party pins alone, so nothing caught one going stale. The first run
//! found five, in the agent skill's copy of the workspace dependency table:
//! `tower-http` 0.6 and the four OpenTelemetry crates on 0.31/0.32, two lines
//! behind.
//!
//! # Truth set
//!
//! `[workspace.dependencies]` of the root `Cargo.toml`: each entry with a
//! `version`, reduced to its compatibility line (`1.2.0` → `1`, `0.21` →
//! `0.21`, `>=0.3, <0.4` → `0.3`). `autumn-*` crates are skipped; they are
//! `check-docs-versions.sh`'s.
//!
//! # Corpus
//!
//! The pages [`super::crate_imports::corpus`] reads: the reader-facing
//! corpus less the versioned release migration guides, which record pins of
//! a release that has shipped. Every `toml` fence is read. A dependency is
//! any key with a version (`name = "1"` or `name = { version = "1", … }`)
//! under a `[…dependencies]` table or before the fence's first table header
//! (a bare list to paste under `[dependencies]`), and the `version` key of a
//! `[dependencies.<name>]` table. Only names in the truth set are compared,
//! and a value with no leading version number (`"redis://…"`) is not a pin.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::docs::crate_imports::{fences, norm};
use crate::docs::re::pattern;

/// How to fix a defect, printed to stderr on failure.
const FIX_HINT: &str = "
FAIL: a page pins a crate to a different release line than the framework
builds against (above). The reader's app then holds two copies of the crate,
and types or traits that cross into autumn_web stop matching, with an error
that does not name the pin. Pin the line `[workspace.dependencies]` in the
root Cargo.toml uses.
";

const WORKSPACE: &str = "Cargo.toml";

pattern! {
    /// A `[dependencies]`-shaped table header, optionally target-scoped.
    static DEP_TABLE = r"^\s*\[(?:[A-Za-z0-9_.\-]+\.)?(?:dev-|build-)?dependencies\]\s*$";
}
pattern! {
    /// A `[dependencies.<name>]` table header: the crate is the last segment.
    static DEP_SUBTABLE = r"^\s*\[(?:[A-Za-z0-9_.\-]+\.)?(?:dev-|build-)?dependencies\.([A-Za-z0-9_\-]+)\]\s*$";
}
pattern! {
    /// Any table header.
    static TABLE = r"^\s*\[";
}
pattern! {
    /// `name = "1"`.
    static DEP_STRING = r#"^\s*([A-Za-z0-9_\-]+)\s*=\s*"([^"]*)""#;
}
pattern! {
    /// `name = { … version = "1" … }`.
    static DEP_INLINE = r#"^\s*([A-Za-z0-9_\-]+)\s*=\s*\{[^}]*\bversion\s*=\s*"([^"]*)""#;
}
pattern! {
    /// `version = "1"` inside a `[dependencies.<name>]` table.
    static VERSION_KEY = r#"^\s*version\s*=\s*"([^"]*)""#;
}

/// A pin on another line than the workspace's.
#[derive(Debug, PartialEq, Eq)]
pub struct Defect {
    pub page: String,
    pub line: usize,
    pub krate: String,
    pub pinned: String,
    pub expected: String,
}

/// The result of one run.
#[derive(Debug, Default)]
pub struct Report {
    pub corpus: usize,
    pub checked: usize,
    pub defects: Vec<Defect>,
}

/// The compatibility line of a version requirement: the part Cargo treats
/// as breaking. `None` for a requirement with no leading version (`*`).
fn line_of(req: &str) -> Option<String> {
    let first = req.split(',').next()?.trim();
    let bare = first.trim_start_matches(['^', '~', '=', '>', '<', ' ']);
    let parts: Vec<u64> = bare
        .split('.')
        .map_while(|p| p.parse::<u64>().ok())
        .collect();
    match parts.as_slice() {
        [major, ..] if *major > 0 => Some(major.to_string()),
        [0] => Some("0".to_owned()),
        [0, minor, ..] if *minor > 0 => Some(format!("0.{minor}")),
        [0, 0] => Some("0.0".to_owned()),
        [0, 0, patch, ..] => Some(format!("0.0.{patch}")),
        _ => None,
    }
}

/// The workspace's line for each third-party dependency, by normalized name.
fn workspace_lines(manifest: &str) -> Result<BTreeMap<String, String>> {
    let doc: toml::Table = toml::from_str(manifest).context("parsing Cargo.toml")?;
    let deps = doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
        .context("Cargo.toml has no [workspace.dependencies]")?;
    let mut out = BTreeMap::new();
    for (name, spec) in deps {
        if name.starts_with("autumn") {
            continue;
        }
        let req = match spec {
            toml::Value::String(s) => Some(s.as_str()),
            toml::Value::Table(t) => t.get("version").and_then(toml::Value::as_str),
            _ => None,
        };
        if let Some(line) = req.and_then(line_of) {
            out.insert(norm(name), line);
        }
    }
    Ok(out)
}

/// Every `(line number, crate, requirement)` pin in a `toml` fence body.
fn pins(body: &[(usize, String)]) -> Vec<(usize, String, String)> {
    let mut out = Vec::new();
    // A fence that opens on keys with no table header is a dependency list
    // to paste under `[dependencies]`, the shape most pages show.
    let mut in_deps = true;
    let mut subtable: Option<String> = None;
    for (line_no, line) in body {
        if TABLE.is_match(line) {
            in_deps = DEP_TABLE.is_match(line);
            subtable = DEP_SUBTABLE.captures(line).map(|c| c[1].to_owned());
            continue;
        }
        if let Some(name) = &subtable {
            if let Some(c) = VERSION_KEY.captures(line) {
                out.push((*line_no, name.clone(), c[1].to_owned()));
            }
            continue;
        }
        if !in_deps {
            continue;
        }
        if let Some(c) = DEP_STRING
            .captures(line)
            .or_else(|| DEP_INLINE.captures(line))
        {
            out.push((*line_no, c[1].to_owned(), c[2].to_owned()));
        }
    }
    out
}

/// Check `pages` against the workspace's lines.
#[must_use]
pub fn check_pages(pages: &[(String, String)], lines: &BTreeMap<String, String>) -> Report {
    let mut report = Report {
        corpus: pages.len(),
        ..Report::default()
    };
    for (page, text) in pages {
        for (info, body) in fences(text) {
            if info.split([',', ' ']).next() != Some("toml") {
                continue;
            }
            for (line_no, krate, req) in pins(&body) {
                let Some(expected) = lines.get(&norm(&krate)) else {
                    continue;
                };
                report.checked += 1;
                if let Some(pinned) = line_of(&req)
                    && &pinned != expected
                {
                    report.defects.push(Defect {
                        page: page.clone(),
                        line: line_no,
                        krate,
                        pinned: req,
                        expected: expected.clone(),
                    });
                }
            }
        }
    }
    report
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
    let lines = workspace_lines(&read(WORKSPACE)?)?;
    if lines.is_empty() {
        bail!("{WORKSPACE} [workspace.dependencies] has no versioned third-party crate");
    }
    let pages = super::crate_imports::corpus(root)?
        .into_iter()
        .map(|p| read(&p).map(|t| (p, t)))
        .collect::<Result<Vec<_>>>()?;
    Ok(check_pages(&pages, &lines))
}

/// Run the gate and print its report.
///
/// # Errors
///
/// Returns an error when the gate cannot run, or on a failed write.
pub fn run(root: &Path, out: &mut impl Write) -> Result<bool> {
    writeln!(
        out,
        "Checking third-party dependency pins in the reader-facing docs..."
    )?;
    let report = check(root)?;
    writeln!(
        out,
        "corpus: {} reader-facing markdown files",
        report.corpus
    )?;
    writeln!(
        out,
        "checked: {} pins of crates in [workspace.dependencies]",
        report.checked
    )?;
    for d in &report.defects {
        writeln!(
            out,
            "{}:{}: `{} = \"{}\"` is not on the framework's line `{}`",
            d.page, d.line, d.krate, d.pinned, d.expected
        )?;
    }
    writeln!(out, "\ndefects: {}", report.defects.len())?;
    if report.defects.is_empty() {
        writeln!(out, "Dependency pin gate OK.")?;
        Ok(true)
    } else {
        eprintln!("{FIX_HINT}");
        Ok(false)
    }
}

/// The truth set (`--list`): `crate line`, one per line.
///
/// # Errors
///
/// When `Cargo.toml` cannot be read or parsed.
pub fn surface(root: &Path) -> Result<Vec<String>> {
    let manifest = crate::docs::corpus::read(&root.join(WORKSPACE))
        .with_context(|| format!("reading {WORKSPACE}"))?;
    Ok(workspace_lines(&manifest)?
        .into_iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(items: &[(&str, &str)]) -> BTreeMap<String, String> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn run_on(pages: &[(&str, &str)], truth: &[(&str, &str)]) -> Report {
        let pages: Vec<(String, String)> = pages
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect();
        check_pages(&pages, &lines(truth))
    }

    #[test]
    fn the_line_is_the_part_cargo_treats_as_breaking() {
        assert_eq!(line_of("1.2.0").as_deref(), Some("1"));
        assert_eq!(line_of("1").as_deref(), Some("1"));
        assert_eq!(line_of("^0.21").as_deref(), Some("0.21"));
        assert_eq!(line_of("0.21.3").as_deref(), Some("0.21"));
        assert_eq!(line_of("~0.7").as_deref(), Some("0.7"));
        assert_eq!(line_of(">=0.3, <0.4").as_deref(), Some("0.3"));
        assert_eq!(line_of("=0.0.4").as_deref(), Some("0.0.4"));
        assert_eq!(line_of("0").as_deref(), Some("0"));
        assert_eq!(line_of("*"), None);
        assert_eq!(line_of(""), None);
    }

    #[test]
    fn a_pin_on_an_older_line_is_a_defect() {
        let r = run_on(
            &[(
                "docs/guide/forms.md",
                "```toml\n[dependencies]\nvalidator = { version = \"0.20\", features = [\"derive\"] }\nserde = \"1.0.200\"\n```\n",
            )],
            &[("validator", "0.21"), ("serde", "1")],
        );
        assert_eq!(r.checked, 2);
        assert_eq!(
            r.defects,
            vec![Defect {
                page: "docs/guide/forms.md".into(),
                line: 3,
                krate: "validator".into(),
                pinned: "0.20".into(),
                expected: "0.21".into(),
            }]
        );
    }

    #[test]
    fn a_dash_and_an_underscore_name_one_crate() {
        let r = run_on(
            &[(
                "a.md",
                "```toml\n[dependencies]\ntower-http = \"0.6\"\n```\n",
            )],
            &[("tower_http", "0.7")],
        );
        assert_eq!(r.defects.len(), 1);
    }

    #[test]
    fn a_subtable_pin_is_read() {
        let r = run_on(
            &[(
                "a.md",
                "```toml\n[dependencies.maud]\nversion = \"0.26\"\nfeatures = [\"axum\"]\n```\n",
            )],
            &[("maud", "0.27")],
        );
        assert_eq!(r.defects.len(), 1);
        assert_eq!(r.defects[0].line, 3);
    }

    #[test]
    fn a_bare_list_before_any_header_is_a_dependency_list() {
        let r = run_on(
            &[(
                "a.md",
                "```toml
tower-http = { version = \"0.6\", features = [\"cors\"] }
redis = \"redis://localhost\"
[log]
maud = \"0.1\"
```
",
            )],
            &[("tower_http", "0.7"), ("redis", "1"), ("maud", "0.27")],
        );
        assert_eq!(r.checked, 2, "{r:?}");
        assert_eq!(r.defects.len(), 1);
        assert_eq!(r.defects[0].krate, "tower-http");
    }

    #[test]
    fn keys_outside_a_dependency_table_are_not_pins() {
        let r = run_on(
            &[(
                "a.md",
                "```toml\n[package]\nversion = \"0.1\"\n[features]\nmaud = \"0.1\"\n[workspace.package]\nversion = \"9\"\n```\n",
            )],
            &[("maud", "0.27")],
        );
        assert_eq!(r.checked, 0);
        assert!(r.defects.is_empty());
    }

    #[test]
    fn unpinned_and_unknown_crates_are_skipped() {
        let r = run_on(
            &[(
                "a.md",
                "```toml\n[dependencies]\nmaud = { workspace = true }\nlocal = { path = \"../x\" }\nnot-ours = \"3\"\nany = \"*\"\n```\n",
            )],
            &[("maud", "0.27"), ("any", "1")],
        );
        assert_eq!(r.checked, 1);
        assert!(r.defects.is_empty());
    }

    #[test]
    fn only_toml_fences_are_read() {
        let r = run_on(
            &[(
                "a.md",
                "```text\n[dependencies]\nmaud = \"0.1\"\n```\n\n```toml,ignore\n[dependencies]\nmaud = \"0.1\"\n```\n",
            )],
            &[("maud", "0.27")],
        );
        assert_eq!(r.defects.len(), 1);
        assert_eq!(r.defects[0].line, 8);
    }

    #[test]
    fn target_scoped_and_dev_tables_are_dependency_tables() {
        let r = run_on(
            &[(
                "a.md",
                "```toml\n[dev-dependencies]\ntokio = \"0.2\"\n[target.'cfg(unix)'.dependencies]\nserde = \"0.9\"\n```\n",
            )],
            &[("tokio", "1"), ("serde", "1")],
        );
        assert_eq!(r.defects.len(), 1, "{:?}", r.defects);
    }

    #[test]
    fn the_workspace_table_is_read_and_autumn_crates_are_left_out() {
        let l = workspace_lines(
            "[workspace.dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nhttp = \"1\"\ntime = { version = \">=0.3, <0.4\" }\nautumn-macros = { path = \"m\", version = \"0.11.0\" }\nlocal = { path = \"x\" }\n",
        )
        .unwrap();
        assert_eq!(l, lines(&[("serde", "1"), ("http", "1"), ("time", "0.3")]));
        assert!(workspace_lines("[package]\nname = \"x\"\n").is_err());
    }

    #[test]
    fn this_tree_passes() {
        assert!(run(crate::repo_root(), &mut Vec::new()).unwrap());
    }

    #[test]
    fn this_tree_has_a_truth_set() {
        let s = surface(crate::repo_root()).unwrap();
        assert!(s.iter().any(|l| l.starts_with("validator ")), "{s:?}");
        assert!(s.iter().any(|l| l.starts_with("maud ")), "{s:?}");
    }
}
