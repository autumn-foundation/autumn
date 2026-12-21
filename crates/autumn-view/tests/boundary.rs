//! The crate's edges: what it depends on, and the structural rules its
//! guarantees rest on.
//!
//! The core stays std-only: a crate of views and a native client both build
//! it without the web stack. The `constela` feature lowers a document a
//! language model wrote, so it keeps the two rules its safety argument rests
//! on: one place builds `View::Raw`, and the module carries the panic gate.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The repository root, two levels above this crate.
fn workspace_root() -> PathBuf {
    root().join("../..")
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

/// The dependencies, in manifest order.
const DEPENDENCIES: &[&str] = &[
    "autumn-ui",
    "autumn-web",
    "maud",
    "serde",
    "serde_json",
    "thiserror",
];

#[test]
fn every_dependency_is_optional_and_the_default_is_empty() {
    let manifest = read(&root().join("Cargo.toml"));
    assert_eq!(
        table_keys(&manifest, "dependencies"),
        DEPENDENCIES,
        "a new dependency must be argued in ADR 0060 first"
    );
    for dep in DEPENDENCIES {
        let line = table_line(&manifest, "dependencies", dep);
        assert!(line.contains("optional = true"), "not optional: {line}");
    }
    assert!(
        manifest.contains("default = []"),
        "the default build must be std only"
    );
    assert!(
        table_keys(&manifest, "build-dependencies").is_empty(),
        "no [build-dependencies]: they build for every crate that depends on this one"
    );
    assert!(
        manifest.contains("publish = false"),
        "unpublished until ADR 0060 is accepted"
    );
}

/// The lowering builds a `View` and counts its wire encoding. It needs the
/// core, `wire` and autumn-web's `constela` module, never the HTML renderer.
#[test]
fn the_constela_feature_is_wire_and_autumn_webs_constela_module() {
    let manifest = read(&root().join("Cargo.toml"));
    assert_eq!(
        table_line(&manifest, "features", "constela"),
        r#"constela = ["wire", "dep:autumn-web", "dep:thiserror"]"#,
        "the lowering renders nothing, so it must not need `html`"
    );
    let web = table_line(&manifest, "dependencies", "autumn-web");
    assert!(
        web.contains("default-features = false") && web.contains(r#"features = ["constela"]"#),
        "autumn-web with the constela module alone: {web}"
    );
}

/// Dev-dependencies build only for this crate's own tests: never for a crate
/// that depends on autumn-view, and never into a native client's lockfile.
/// The `constela` test binary needs proptest, and autumn-web's `markdown`
/// feature to reach the `markdown` node kind. Nothing else goes here: every
/// entry is built by each `cargo test -p autumn-view`, with or without
/// features.
#[test]
fn dev_dependencies_are_the_constela_tests_and_nothing_else() {
    let manifest = read(&root().join("Cargo.toml"));
    assert_eq!(
        table_keys(&manifest, "dev-dependencies"),
        ["autumn-web", "proptest"],
        "a new dev-dependency builds in every `cargo test -p autumn-view`"
    );
    let web = table_line(&manifest, "dev-dependencies", "autumn-web");
    assert!(
        web.contains("default-features = false")
            && web.contains(r#"features = ["constela", "markdown"]"#),
        "the tests' autumn-web is the lowering's plus `markdown`: {web}"
    );
    let test = manifest
        .split("[[test]]")
        .find(|block| block.contains(r#"name = "constela""#))
        .expect("a [[test]] named constela");
    assert!(
        test.contains(r#"required-features = ["constela"]"#),
        "the constela tests build only with the feature: {test}"
    );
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
        "autumn_web",
        "serde_json",
        "thiserror",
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

/// The `constela` feature depends on autumn-web. If autumn-web named
/// autumn-view, that would be a package cycle.
#[test]
fn autumn_web_does_not_name_autumn_view() {
    let manifest = read(&root().join("../autumn-web/Cargo.toml"));
    assert!(
        !manifest.contains("autumn-view"),
        "autumn-web must not depend on autumn-view: the `constela` feature \
         depends on autumn-web, so that would be a package cycle (ADR 0060, \
         amendment 1)"
    );
}

/// The quoted entries of a `key = [ "…", … ]` array in a manifest, on one
/// line or across several.
fn manifest_array(manifest: &str, key: &str) -> Vec<String> {
    let Some(at) = manifest
        .lines()
        .position(|line| line.trim_start().starts_with(&format!("{key} = [")))
    else {
        return Vec::new();
    };
    let mut text = String::new();
    for line in manifest.lines().skip(at) {
        let line = line.split('#').next().unwrap_or_default();
        text.push_str(line);
        if line.contains(']') {
            break;
        }
    }
    text.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The lowering was the `autumn-view-constela` crate until it became the
/// `constela` feature. No manifest of the workspace, or of a workspace it
/// excludes, may bring that package back beside the feature.
#[test]
fn no_workspace_manifest_names_the_folded_crate() {
    let old = ["autumn", "view", "constela"].join("-");
    let root_manifest = read(&workspace_root().join("Cargo.toml"));
    let members = manifest_array(&root_manifest, "members");
    assert!(
        members.iter().any(|m| m == "crates/autumn-view"),
        "could not read the workspace members: {members:?}"
    );
    let mut named = Vec::new();
    if root_manifest.contains(&old) {
        named.push("Cargo.toml".to_owned());
    }
    for dir in members
        .iter()
        .chain(&manifest_array(&root_manifest, "exclude"))
    {
        let path = workspace_root().join(dir).join("Cargo.toml");
        if path.is_file() && read(&path).contains(&old) {
            named.push(format!("{dir}/Cargo.toml"));
        }
    }
    assert!(
        named.is_empty(),
        "{named:?} name {old}, which is autumn-view's `constela` feature now"
    );
    assert!(
        !workspace_root().join("crates").join(&old).exists(),
        "crates/{old} is back; the lowering lives in src/constela/"
    );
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
fn the_lowering_builds_view_raw_in_exactly_one_place() {
    let mut sites = Vec::new();
    for (name, source) in sources(&root().join("src/constela")) {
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
        sites[0].starts_with("src/constela/raw.rs:"),
        "View::Raw is built outside src/constela/raw.rs: {sites:?}"
    );
    let raw = read(&root().join("src/constela/raw.rs"));
    assert!(
        production(&raw).contains(".to_markup()"),
        "Raw holds Constela's own serializer output"
    );
}

/// `cargo clippy --workspace` compiles `src/constela/` only while a workspace
/// member turns the feature on, because cargo unifies a package's features
/// across the members it builds. That run is what compiles the module's
/// panic gate. `scripts/check-panic-gate.sh` lists the module as `default`,
/// compiled by the plain workspace clippy, and reads only `-p autumn-web`
/// lanes, so this test is what proves the label true.
#[test]
fn a_workspace_member_turns_the_constela_feature_on() {
    let root_manifest = read(&workspace_root().join("Cargo.toml"));
    let members = manifest_array(&root_manifest, "members");
    let enabled = members
        .iter()
        .filter(|dir| dir.as_str() != "crates/autumn-view")
        .any(|dir| {
            let path = workspace_root().join(dir).join("Cargo.toml");
            path.is_file()
                && read(&path)
                    .lines()
                    .any(|line| line.starts_with("autumn-view =") && line.contains(r#""constela""#))
        });
    assert!(
        enabled,
        "no workspace member turns on autumn-view's `constela` feature, so the \
         workspace clippy no longer compiles src/constela/mod.rs and its panic \
         gate. Add a `cargo clippy -p autumn-view --features constela` lane to \
         xtask/src/lanes.rs (autumn-web needs its default features there to \
         lint clean)."
    );
}

#[test]
fn the_constela_module_carries_the_panic_gate() {
    let module = read(&root().join("src/constela/mod.rs"));
    assert!(module.contains("// autumn-panic-gate: request-path module"));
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
        assert!(module.contains(lint), "the gate does not deny {lint}");
    }
    let lib = read(&root().join("src/lib.rs"));
    assert!(lib.contains("#![forbid(unsafe_code)]"));
    let gate = read(&workspace_root().join("scripts/check-panic-gate.sh"));
    assert!(
        gate.contains("\n  crates/autumn-view/src/constela/mod.rs:default\n"),
        "scripts/check-panic-gate.sh does not list the constela module as \
         `default`, the module the plain workspace clippy compiles"
    );
}
