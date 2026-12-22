//! The crate's edges. It is the one user-content sanitizer, and it sits at
//! the bottom of the graph: autumn-web and autumn-constela both depend on it,
//! so it may depend on neither, nor on any other autumn-* crate.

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

/// The crate's manifest as written. In a packaged `.crate`, cargo rewrites
/// `Cargo.toml` into a normalized form and keeps the original as
/// `Cargo.toml.orig`; these checks are about the original.
fn manifest() -> String {
    let orig = root().join("Cargo.toml.orig");
    if orig.is_file() {
        read(&orig)
    } else {
        read(&root().join("Cargo.toml"))
    }
}

/// The header of each table whose name ends in `dependencies` (any target
/// too), with the names its entries declare and every `package = "…"` they
/// rename to.
fn dependency_names(manifest: &str) -> Vec<(String, String)> {
    let mut names = Vec::new();
    let mut header = String::new();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            line.trim_matches(['[', ']']).clone_into(&mut header);
            if let Some((table, name)) = header.rsplit_once('.')
                && table.ends_with("dependencies")
            {
                names.push((header.clone(), name.trim_matches('"').to_owned()));
            }
            continue;
        }
        let in_deps = header.ends_with("dependencies")
            || header
                .rsplit_once('.')
                .is_some_and(|(table, _)| table.ends_with("dependencies"));
        if !in_deps || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim().trim_matches('"');
            if key != "package" && header.ends_with("dependencies") {
                names.push((header.clone(), key.to_owned()));
            }
            let target = if key == "package" { line } else { value };
            if let Some(rest) = target.split("package").nth(1)
                && let Some(package) = rest
                    .trim_start()
                    .strip_prefix('=')
                    .and_then(|r| r.trim_start().strip_prefix('"'))
                    .and_then(|r| r.split('"').next())
            {
                names.push((header.clone(), package.to_owned()));
            }
        }
    }
    names
}

#[test]
fn the_dependencies_are_the_parser_the_sanitizer_and_thiserror() {
    let manifest = manifest();
    let names: Vec<(String, String)> = dependency_names(&manifest);
    assert_eq!(
        names,
        [
            ("dependencies".to_owned(), "ammonia".to_owned()),
            ("dependencies".to_owned(), "pulldown-cmark".to_owned()),
            ("dependencies".to_owned(), "thiserror".to_owned()),
        ],
        "a new dependency builds into every app with rich text"
    );
    assert!(
        !manifest.contains("[features]"),
        "the sanitizer has one build: no features"
    );
}

#[test]
fn no_dependency_table_names_an_autumn_crate() {
    let manifest = manifest();
    let autumn: Vec<(String, String)> = dependency_names(&manifest)
        .into_iter()
        .filter(|(_, name)| name.starts_with("autumn"))
        .collect();
    assert!(
        autumn.is_empty(),
        "autumn-rich-text sits below autumn-web and autumn-constela: {autumn:?}"
    );
}

#[test]
fn dependency_names_reads_renames_and_dotted_tables() {
    let manifest = "[package]\nname = \"x\"\n\
        [dev-dependencies]\nweb = { package = \"autumn-web\" }\n\
        [target.'cfg(unix)'.dependencies.v]\npackage = \"autumn-view\"\n";
    let names: Vec<String> = dependency_names(manifest)
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(names, ["web", "autumn-web", "v", "autumn-view"]);
}

#[test]
fn production_code_denies_unwrap() {
    let lib = read(&root().join("src/lib.rs"));
    assert!(lib.contains("#![cfg_attr(not(test), deny(clippy::unwrap_used))]"));
}
