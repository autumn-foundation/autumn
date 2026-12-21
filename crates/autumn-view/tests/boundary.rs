//! The crate's edges: what it depends on, and the structural rules its
//! guarantees rest on.
//!
//! The core stays std-only: a crate of views and a native client both build
//! it without the web stack. Nothing here depends on autumn-web, so the
//! framework may one day depend on this crate behind an optional feature.
//!
//! The `constela` feature lowers a document a language model wrote, so it
//! keeps the two rules its safety argument rests on: one place builds
//! `View::Raw`, and the module carries the panic gate.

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
    "autumn-constela",
    "autumn-ui",
    "http",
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
/// core, `wire` and the Constela engine, never the HTML renderer. `http` is
/// the crate `ConstelaError::http_status` already returns a type from, so a
/// refusal maps to the same status code.
#[test]
fn the_constela_feature_is_wire_and_autumn_constela() {
    let manifest = read(&root().join("Cargo.toml"));
    assert_eq!(
        table_line(&manifest, "features", "constela"),
        r#"constela = ["wire", "dep:autumn-constela", "dep:http", "dep:thiserror"]"#,
        "the lowering renders nothing, so it must not need `html`"
    );
    let engine = table_line(&manifest, "dependencies", "autumn-constela");
    assert!(
        !engine.contains("features"),
        "the lowering needs the engine alone; the `markdown` node kind is the \
         app's choice: {engine}"
    );
}

/// Dev-dependencies build only for this crate's own tests: never for a crate
/// that depends on autumn-view, and never into a native client's lockfile.
/// The `constela` test binary needs proptest, and autumn-constela's
/// `markdown` feature to reach the `markdown` node kind through the real
/// sanitizer. Nothing else goes here: every entry is built by each `cargo
/// test -p autumn-view`, with or without features.
#[test]
fn dev_dependencies_are_the_constela_tests_and_nothing_else() {
    let manifest = read(&root().join("Cargo.toml"));
    assert_eq!(
        table_keys(&manifest, "dev-dependencies"),
        ["autumn-constela", "proptest"],
        "a new dev-dependency builds in every `cargo test -p autumn-view`"
    );
    let engine = table_line(&manifest, "dev-dependencies", "autumn-constela");
    assert!(
        engine.contains(r#"features = ["markdown"]"#),
        "the tests' autumn-constela is the lowering's plus `markdown`: {engine}"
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

/// One dependency entry of a manifest: the table header it sits under, the
/// line that declares it, and the package it names. The package is the key,
/// or the `package = "…"` it renames.
struct DependencyEntry {
    header: String,
    line: String,
    package: String,
}

/// The value of `package = "…"` on a line or in a table body, if any.
fn renamed_package(text: &str) -> Option<String> {
    let at = text.find("package")?;
    let rest = text[at + "package".len()..]
        .trim_start()
        .strip_prefix('=')?;
    let rest = rest.trim_start().strip_prefix('"')?;
    rest.split('"').next().map(str::to_owned)
}

/// Every entry of every dependency table: `[dependencies]`,
/// `[dev-dependencies]`, `[build-dependencies]`, each
/// `[target.….dependencies]`, and the `[dependencies.<name>]` table form.
fn dependency_entries(manifest: &str) -> Vec<DependencyEntry> {
    let mut entries: Vec<DependencyEntry> = Vec::new();
    let mut header = String::new();
    // Set while inside a `[….dependencies.<name>]` table.
    let mut dotted: Option<usize> = None;
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            line.clone_into(&mut header);
            dotted = None;
            let inner = line.trim_start_matches('[').trim_end_matches(']');
            if let Some((table, name)) = inner.rsplit_once('.')
                && table.ends_with("dependencies")
            {
                entries.push(DependencyEntry {
                    header: header.clone(),
                    line: line.to_owned(),
                    package: name.trim_matches('"').to_owned(),
                });
                dotted = Some(entries.len() - 1);
            }
            continue;
        }
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(index) = dotted {
            // A `package = "…"` inside `[dependencies.<name>]` renames it.
            if let Some(package) = renamed_package(line)
                && line.trim_start().starts_with("package")
            {
                entries[index].package = package;
            }
            entries[index].line.push('\n');
            entries[index].line.push_str(line);
            continue;
        }
        let inner = header.trim_start_matches('[').trim_end_matches(']');
        if !inner.ends_with("dependencies") {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim().trim_matches('"').to_owned();
            entries.push(DependencyEntry {
                header: header.clone(),
                line: line.to_owned(),
                package: renamed_package(value).unwrap_or(key),
            });
        }
    }
    entries
}

#[test]
fn dependency_entries_reads_every_form() {
    let manifest = "[package]\nname = \"x\"\n\
        [dependencies]\na = \"1\"\nweb = { package = \"autumn-web\", path = \"../w\" }\n\
        [dev-dependencies]\nautumn-web = { path = \"../w\" }\n\
        [target.'cfg(unix)'.build-dependencies]\nb = \"1\"\n\
        [dependencies.c]\npackage = \"autumn-web\"\npath = \"../w\"\n\
        [features]\nd = [\"autumn-web\"]\n";
    let found: Vec<(String, String)> = dependency_entries(manifest)
        .into_iter()
        .map(|entry| (entry.header, entry.package))
        .collect();
    assert_eq!(
        found,
        [
            ("[dependencies]".to_owned(), "a".to_owned()),
            ("[dependencies]".to_owned(), "autumn-web".to_owned()),
            ("[dev-dependencies]".to_owned(), "autumn-web".to_owned()),
            (
                "[target.'cfg(unix)'.build-dependencies]".to_owned(),
                "b".to_owned()
            ),
            ("[dependencies.c]".to_owned(), "autumn-web".to_owned()),
        ]
    );
}

/// autumn-view sits below the framework. If it named autumn-web in any
/// dependency table, dev and build included, autumn-web could never use it
/// behind a feature without closing a cycle: the workspace's dependency graph
/// is a DAG, and `crates/autumn-cli/tests/integration/dependency_dag.rs`
/// checks the whole of it (ADR 0060, amendment 3).
#[test]
fn no_dependency_table_names_autumn_web() {
    let manifest = read(&root().join("Cargo.toml"));
    let named: Vec<String> = dependency_entries(&manifest)
        .into_iter()
        .filter(|entry| entry.package == "autumn-web")
        .map(|entry| format!("{} {}", entry.header, entry.line))
        .collect();
    assert!(
        named.is_empty(),
        "autumn-view depends on autumn-web: {named:?}. Reach Constela through \
         autumn-constela instead"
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
        "autumn_constela",
        "http::",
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

/// autumn-web is web-first and never requires autumn-view. It may depend on
/// autumn-view only as an optional `[dependencies]` entry that its `default`
/// feature never turns on (ADR 0060, amendment 3). Today it names autumn-view
/// nowhere.
#[test]
fn autumn_web_reaches_autumn_view_only_through_an_optional_feature() {
    let manifest = read(&root().join("../autumn-web/Cargo.toml"));
    for entry in dependency_entries(&manifest) {
        if entry.package != "autumn-view" {
            continue;
        }
        assert_eq!(
            entry.header, "[dependencies]",
            "autumn-web names autumn-view outside [dependencies]: {}",
            entry.line
        );
        assert!(
            entry.line.contains("optional = true"),
            "autumn-web must depend on autumn-view only as optional: {}",
            entry.line
        );
    }
    let features = feature_table(&manifest);
    let mut seen = std::collections::BTreeSet::new();
    let mut queue = vec!["default".to_owned()];
    while let Some(feature) = queue.pop() {
        if !seen.insert(feature.clone()) {
            continue;
        }
        for entry in features.get(&feature).into_iter().flatten() {
            let package = entry
                .strip_prefix("dep:")
                .unwrap_or(entry)
                .split('/')
                .next()
                .unwrap_or_default()
                .trim_end_matches('?');
            assert_ne!(
                package, "autumn-view",
                "autumn-web's default features reach autumn-view through \
                 `{feature} = [.. \"{entry}\" ..]`; autumn-view stays opt-in"
            );
            if !entry.contains('/') && !entry.starts_with("dep:") {
                queue.push(entry.clone());
            }
        }
    }
    assert!(
        seen.len() > 1,
        "could not read autumn-web's default features: {seen:?}"
    );
}

/// The `[features]` table of a manifest: each feature and what it turns on,
/// with arrays on one line or across several.
fn feature_table(manifest: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut features = std::collections::BTreeMap::new();
    let mut inside = false;
    // A feature whose array has not closed yet, and its text so far.
    let mut open: Option<(String, String)> = None;
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or_default().trim();
        let (name, text) = if let Some((name, mut text)) = open.take() {
            text.push_str(line);
            (name, text)
        } else if line.starts_with('[') {
            inside = line == "[features]";
            continue;
        } else if let (true, Some((name, value))) = (inside, line.split_once('=')) {
            (name.trim().to_owned(), value.trim().to_owned())
        } else {
            continue;
        };
        if text.contains(']') {
            let entries = text
                .split('"')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect();
            features.insert(name, entries);
        } else {
            open = Some((name, text));
        }
    }
    features
}

#[test]
fn feature_table_reads_one_line_and_several() {
    let manifest = "[features]\ndefault = [\"a\"]\na = [\n  \"dep:b\", # why\n  \"c/d\",\n]\n\
        [dependencies]\nx = [\"no\"]\n";
    let features = feature_table(manifest);
    assert_eq!(features["default"], ["a"]);
    assert_eq!(features["a"], ["dep:b", "c/d"]);
    assert!(!features.contains_key("x"));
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
         xtask/src/lanes.rs."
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
