//! The crate's edges.
//!
//! autumn-constela sits below both crates that use it: autumn-web re-exports
//! it, and autumn-view lowers its evaluated tree. If it named either one, in
//! any dependency table, the graph would close a cycle (ADR 0060, amendment
//! 3). It is also a request-path module from end to end, so the crate root
//! carries the panic gate.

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

/// Whether a table header (without brackets) is a dependency table, or the
/// `[….dependencies.<name>]` form of one entry.
fn is_dependency_table(header: &str) -> bool {
    header.ends_with("dependencies")
        || header
            .rsplit_once('.')
            .is_some_and(|(table, _)| table.ends_with("dependencies"))
}

/// Each dependency a manifest declares, as `(table, package)`: the key, the
/// `[….dependencies.<name>]` name, and every `package = "…"` rename, from
/// `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]` and every
/// `[target.….*]` form of them.
fn dependency_names(manifest: &str) -> Vec<(String, String)> {
    let mut names = Vec::new();
    let mut header = String::new();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            line.trim_matches(['[', ']']).clone_into(&mut header);
            if !header.ends_with("dependencies")
                && let Some((table, name)) = header.rsplit_once('.')
                && table.ends_with("dependencies")
            {
                names.push((table.to_owned(), name.trim_matches('"').to_owned()));
            }
            continue;
        }
        if !is_dependency_table(&header) || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        if key != "package" && header.ends_with("dependencies") {
            names.push((header.clone(), key.to_owned()));
        }
        let target = if key == "package" { line } else { value };
        if let Some(package) = target
            .split("package")
            .nth(1)
            .and_then(|rest| rest.trim_start().strip_prefix('='))
            .and_then(|rest| rest.trim_start().strip_prefix('"'))
            .and_then(|rest| rest.split('"').next())
        {
            names.push((header.clone(), package.to_owned()));
        }
    }
    names
}

/// The line of `[table]` that names `key`.
fn table_line<'a>(manifest: &'a str, table: &str, key: &str) -> &'a str {
    let header = format!("[{table}]");
    let start = manifest
        .find(&header)
        .unwrap_or_else(|| panic!("no {header}"));
    manifest[start + header.len()..]
        .lines()
        .take_while(|line| !line.starts_with('['))
        .find(|line| line.starts_with(&format!("{key} =")))
        .unwrap_or_else(|| panic!("no {key} in {header}"))
}

fn packages_in(manifest: &str, table: &str) -> Vec<String> {
    dependency_names(manifest)
        .into_iter()
        .filter(|(header, _)| header == table)
        .map(|(_, name)| name)
        .collect()
}

#[test]
fn the_dependencies_are_the_sanitizer_http_maud_and_serde() {
    let manifest = manifest();
    assert_eq!(
        packages_in(&manifest, "dependencies"),
        ["autumn-rich-text", "http", "maud", "serde", "serde_json"],
        "every dependency builds into every app with generated UI and into \
         every native client that lowers it"
    );
    assert!(
        table_line(&manifest, "dependencies", "autumn-rich-text").contains("optional = true"),
        "the sanitizer builds only for the `markdown` node kind"
    );
    assert_eq!(table_line(&manifest, "features", "default"), "default = []");
    assert_eq!(
        table_line(&manifest, "features", "markdown"),
        r#"markdown = ["dep:autumn-rich-text"]"#
    );
    assert!(
        packages_in(&manifest, "build-dependencies").is_empty(),
        "no [build-dependencies]: they build for every crate that depends on this one"
    );
}

#[test]
fn the_dev_dependencies_are_the_memory_gate_and_proptest() {
    let manifest = manifest();
    assert_eq!(
        packages_in(&manifest, "dev-dependencies"),
        ["allocation-counter", "proptest"]
    );
}

#[test]
fn no_dependency_table_names_autumn_web_or_autumn_view() {
    let manifest = manifest();
    let named: Vec<(String, String)> = dependency_names(&manifest)
        .into_iter()
        .filter(|(_, name)| name == "autumn-web" || name == "autumn-view")
        .collect();
    assert!(
        named.is_empty(),
        "autumn-constela sits below autumn-web and autumn-view: {named:?}"
    );
}

#[test]
fn dependency_names_reads_every_form() {
    let manifest = "[package]\nname = \"x\"\n\
        [dev-dependencies]\nweb = { package = \"autumn-web\" }\n\
        [target.'cfg(unix)'.build-dependencies]\nb = \"1\"\n\
        [target.'cfg(unix)'.dependencies.v]\npackage = \"autumn-view\"\n\
        [features]\nf = [\"autumn-web\"]\n";
    let names: Vec<String> = dependency_names(manifest)
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(names, ["web", "autumn-web", "b", "v", "autumn-view"]);
}

/// Every `.rs` file under `dir`, with its path relative to the crate.
fn sources(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("read a source dir") {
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

/// A doc comment may say how autumn-web re-exports this crate. Code may not
/// name either crate: it would not compile without the dependency, and the
/// dependency is the cycle.
#[test]
fn no_code_names_autumn_web_or_autumn_view() {
    // Built at run time, so this file does not name the paths it bans.
    let banned: Vec<String> = ["web", "view"]
        .iter()
        .flat_map(|krate| {
            let path = format!("autumn_{krate}");
            [
                format!("{path}::"),
                format!("use {path}"),
                format!("crate {path}"),
            ]
        })
        .collect();
    let mut found = Vec::new();
    for dir in ["src", "tests"] {
        for (name, source) in sources(&root().join(dir)) {
            for (n, line) in source.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                if banned.iter().any(|path| line.contains(path.as_str())) {
                    found.push(format!("{name}:{}: {line}", n + 1));
                }
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn the_crate_root_carries_the_panic_gate() {
    let lib = read(&root().join("src/lib.rs"));
    assert!(lib.contains("// autumn-panic-gate: request-path module"));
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
    assert!(lib.contains("#![forbid(unsafe_code)]"));
}
