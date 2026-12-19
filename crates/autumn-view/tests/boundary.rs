//! The core stays std-only: a crate of views and a native client both build
//! it without the web stack.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A file of this crate, with LF line ends: a Windows checkout may use CRLF.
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

#[test]
fn every_dependency_is_optional_and_the_default_is_empty() {
    let manifest = read(&root().join("Cargo.toml"));
    assert_eq!(
        table_keys(&manifest, "dependencies"),
        ["autumn-ui", "maud", "serde", "serde_json"],
        "a new dependency must be argued in ADR 0060 first"
    );
    for line in manifest.lines().filter(|l| {
        ["autumn-ui", "maud", "serde", "serde_json"]
            .iter()
            .any(|dep| l.starts_with(&format!("{dep} =")))
    }) {
        assert!(line.contains("optional = true"), "not optional: {line}");
    }
    assert!(
        manifest.contains("default = []"),
        "the default build must be std only"
    );
    for table in ["dev-dependencies", "build-dependencies"] {
        assert!(
            table_keys(&manifest, table).is_empty(),
            "no [{table}]: they build with every `cargo test -p` of a view crate"
        );
    }
}

/// The modules that build with no feature.
const CORE: &[&str] = &[
    "action.rs",
    "headless.rs",
    "key.rs",
    "lib.rs",
    "outcome.rs",
    "token.rs",
    "view.rs",
];

#[test]
fn the_core_names_no_dependency_and_does_no_io() {
    let banned = [
        "maud",
        "autumn_ui",
        "serde_json",
        "tokio",
        "std::fs",
        "std::net",
        "std::env",
        "std::process",
        "SystemTime",
        "Instant",
        ".await",
    ];
    for file in CORE {
        let source = read(&root().join("src").join(file));
        for line in source.lines() {
            // `cfg_attr(feature = "wire", derive(serde::…))` is the one allowed
            // mention of a dependency: it compiles only with the feature on.
            if line.contains("cfg_attr(") || line.trim_start().starts_with("//") {
                continue;
            }
            for word in banned {
                assert!(!line.contains(word), "src/{file} uses `{word}`: {line}");
            }
        }
    }
}

#[test]
fn every_source_file_is_core_or_behind_its_feature() {
    let lib = read(&root().join("src/lib.rs"));
    for entry in std::fs::read_dir(root().join("src")).expect("src dir") {
        let name = entry
            .expect("dir entry")
            .file_name()
            .into_string()
            .expect("utf-8 name");
        if CORE.contains(&name.as_str()) {
            continue;
        }
        let module = name.trim_end_matches(".rs");
        let gated = format!("#[cfg(feature = \"{module}\")]\npub mod {module};");
        assert!(
            lib.contains(&gated),
            "src/{name} is neither core nor behind feature `{module}`"
        );
    }
}
