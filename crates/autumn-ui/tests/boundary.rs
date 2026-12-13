//! The crate stays light: maud by default, the axum seam behind a feature.

use std::path::Path;

/// A file of this crate, with LF line ends: a Windows checkout may use CRLF.
fn read(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"))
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
fn dependencies_are_maud_and_the_optional_axum_seam_only() {
    let manifest = read("Cargo.toml");
    assert_eq!(
        table_keys(&manifest, "dependencies"),
        ["maud", "axum-core", "http"],
        "a new dependency slows every UI crate build"
    );
    for table in ["dev-dependencies", "build-dependencies"] {
        assert!(
            table_keys(&manifest, table).is_empty(),
            "no [{table}]: they build with every `cargo test -p` of a UI crate"
        );
    }
    assert!(
        manifest.contains("default = [\"maud\"]"),
        "the default build must leave the axum seam off"
    );
    for dep in ["axum-core", "http"] {
        let line = manifest
            .lines()
            .find(|l| l.starts_with(&format!("{dep} =")))
            .unwrap_or_else(|| panic!("no {dep} line"));
        assert!(line.contains("optional = true"), "{dep} must be optional");
    }
}

/// Every `.rs` file under `dir`, with its path from `src/`.
fn sources(dir: &Path, prefix: &str, out: &mut Vec<(String, std::path::PathBuf)>) {
    for entry in std::fs::read_dir(dir).expect("src dir") {
        let path = entry.expect("dir entry").path();
        let name = format!("{prefix}{}", path.file_name().unwrap().to_string_lossy());
        if path.is_dir() {
            sources(&path, &format!("{name}/"), out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push((name, path));
        }
    }
}

#[test]
fn the_preview_is_behind_its_feature() {
    let lib = read("src/lib.rs");
    assert!(
        lib.contains("#[cfg(feature = \"preview\")]\npub mod preview;"),
        "the server must not build into a UI crate that did not ask for it"
    );
    assert!(read("Cargo.toml").contains("preview = [\"maud\"]"));
}

#[test]
fn source_does_no_io_and_no_async() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let banned = [
        "autumn_web",
        "diesel",
        "tokio",
        "std::fs",
        "std::net",
        "std::env",
        "SystemTime",
        "Instant::now",
        ".await",
    ];
    let mut files = Vec::new();
    sources(&src, "", &mut files);
    assert!(files.iter().any(|(name, _)| name == "lib.rs"), "{files:?}");
    let mut found = Vec::new();
    for (name, path) in files {
        // The preview server reads files, the socket and the environment.
        // It builds only with the `preview` feature.
        if name.starts_with("preview/") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("source");
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for word in banned {
                if line.contains(word) {
                    found.push(format!("{name}:{}: {word}", n + 1));
                }
            }
            // The axum extractors are the only `async fn`: they read the
            // headers and the extensions only.
            if line.contains("async fn") && name != "theme.rs" && name != "csrf.rs" {
                found.push(format!("{name}:{}: async fn", n + 1));
            }
        }
    }
    assert!(found.is_empty(), "pure markup only: {found:#?}");
}
