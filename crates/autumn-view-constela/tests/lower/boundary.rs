//! The crate's edges: what it depends on, what depends on it, and the two
//! structural rules its safety argument rests on.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A file, with LF line ends: a Windows checkout may use CRLF.
fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

/// The names in one manifest table, such as `[dependencies]`.
fn table_keys(manifest: &str, table: &str) -> Vec<String> {
    let header = format!("[{table}]");
    let mut keys = Vec::new();
    let mut inside = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line == header;
            continue;
        }
        if inside
            && !line.starts_with('#')
            && let Some((key, _)) = line.split_once('=')
        {
            keys.push(key.trim().to_owned());
        }
    }
    keys
}

/// The line of `[dependencies]` that names `dep`.
fn dependency_line<'a>(manifest: &'a str, dep: &str) -> &'a str {
    let start = manifest.find("[dependencies]").expect("[dependencies]");
    manifest[start..]
        .lines()
        .find(|line| line.starts_with(&format!("{dep} =")))
        .unwrap_or_else(|| panic!("no {dep} in [dependencies]"))
}

#[test]
fn dependencies_are_exactly_the_argued_set() {
    let manifest = read(&root().join("Cargo.toml"));
    assert_eq!(
        table_keys(&manifest, "dependencies"),
        [
            "autumn-view",
            "autumn-web",
            "serde",
            "serde_json",
            "thiserror"
        ],
        "a new dependency is argued in ADR 0060 first"
    );
    let view = dependency_line(&manifest, "autumn-view");
    assert!(
        view.contains(r#"features = ["wire"]"#) && !view.contains("html"),
        "the lowering builds a View and counts its encoding; it needs autumn-view's \
         core and wire, never the html renderer: {view}"
    );
    let web = dependency_line(&manifest, "autumn-web");
    assert!(
        web.contains("default-features = false") && web.contains(r#"features = ["constela"]"#),
        "autumn-web with the constela module alone: {web}"
    );
    assert!(
        manifest.contains("publish = false"),
        "unpublished until ADR 0060 is accepted"
    );
}

/// A workspace manifest's `[dependencies]` names, without the version or
/// path that follows.
fn dependencies_of(crate_dir: &str) -> Vec<String> {
    let manifest = read(&root().join("..").join(crate_dir).join("Cargo.toml"));
    table_keys(&manifest, "dependencies")
}

/// The fold-in makes this crate autumn-view's `constela` feature, which
/// depends on autumn-web. If autumn-web named autumn-view, that would be a
/// package cycle.
#[test]
fn autumn_web_does_not_name_autumn_view() {
    let manifest = read(&root().join("../autumn-web/Cargo.toml"));
    assert!(
        !manifest.contains("autumn-view"),
        "autumn-web must not depend on autumn-view: folding this crate into \
         autumn-view would make a package cycle (ADR 0060, amendment 1)"
    );
}

#[test]
fn autumn_view_does_not_name_this_crate() {
    for dir in ["autumn-view", "autumn-web", "autumn-ui"] {
        assert!(
            !dependencies_of(dir)
                .iter()
                .any(|d| d == "autumn-view-constela"),
            "{dir} depends on autumn-view-constela"
        );
        let manifest = read(&root().join("..").join(dir).join("Cargo.toml"));
        assert!(
            !manifest.contains("autumn-view-constela"),
            "{dir}'s manifest names autumn-view-constela"
        );
    }
}

/// Every `.rs` file under `src/`, with its path relative to the crate.
fn sources() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut dirs = vec![root().join("src")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("read src") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path
                    .strip_prefix(root())
                    .expect("under the crate")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((name, read(&path)));
            }
        }
    }
    out.sort();
    out
}

/// The text of `source` above its `#[cfg(test)]` module, if it has one.
fn production(source: &str) -> &str {
    source
        .find("#[cfg(test)]")
        .map_or(source, |at| &source[..at])
}

/// `View::Raw` is the one view the HTML renderer writes unescaped. The
/// lowering builds it in one place, from Constela's own serializer, after a
/// scan that refuses bindings.
#[test]
fn the_crate_builds_view_raw_in_exactly_one_place() {
    let mut sites = Vec::new();
    for (name, source) in sources() {
        for (n, line) in production(&source).lines().enumerate() {
            // `View::Raw { .. }` is a pattern: a rest pattern cannot build one.
            let code = line
                .split("//")
                .next()
                .unwrap_or_default()
                .replace("View::Raw { .. }", "");
            if code.contains("View::Raw {") || code.contains("View::Raw{") {
                sites.push(format!("{name}:{}", n + 1));
            }
        }
    }
    assert_eq!(sites.len(), 1, "View::Raw is built at {sites:?}");
    assert!(
        sites[0].starts_with("src/raw.rs:"),
        "View::Raw is built outside src/raw.rs: {sites:?}"
    );
    let raw = read(&root().join("src/raw.rs"));
    assert!(
        production(&raw).contains(".to_markup()"),
        "Raw holds Constela's own serializer output"
    );
}

#[test]
fn the_crate_root_carries_the_panic_gate() {
    let lib = read(&root().join("src/lib.rs"));
    assert!(lib.contains("// autumn-panic-gate: request-path module"));
    assert!(lib.contains("#![forbid(unsafe_code)]"));
    for lint in [
        "clippy::unwrap_used",
        "clippy::expect_used",
        "clippy::panic",
        "clippy::unreachable",
        "clippy::todo",
        "clippy::unimplemented",
        "clippy::indexing_slicing",
        "clippy::string_slice",
        "clippy::arithmetic_side_effects",
    ] {
        assert!(lib.contains(lint), "the gate does not deny {lint}");
    }
    let gate = read(&root().join("../../scripts/check-panic-gate.sh"));
    assert!(
        gate.contains("crates/autumn-view-constela/src/lib.rs:default"),
        "scripts/check-panic-gate.sh does not list the crate root"
    );
}
