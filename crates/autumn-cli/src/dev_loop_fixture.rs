//! The throwaway copy of an example that `autumn dev-loop-bench` edits.
//!
//! The benchmark edits source files, `autumn.toml` and assets. It does that in
//! a copy outside the repository, so a run that stops half way leaves no edit
//! in the working tree. This module holds the pure half: which examples can be
//! measured, how a member manifest becomes one that builds alone, and what each
//! edit writes. The live half is [`crate::latency_driver`].

use std::path::Path;

use toml::{Table, Value};

use crate::dev_loop_bench::ChangeClass;

/// An example that the warm benchmark can measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExampleSpec {
    /// The package name in the example's `Cargo.toml`.
    pub package: &'static str,
    /// The class that a Rust route edit in this example belongs to.
    pub route_class: ChangeClass,
    /// The source file that the route edit changes.
    pub route_file: &'static str,
    /// Text in `route_file` that the page at `route` shows. The edit adds a
    /// marker after it.
    pub route_text: &'static str,
    /// The page that shows `route_text`.
    pub route: &'static str,
}

/// Every example that the warm benchmark can measure.
pub const EXAMPLES: &[ExampleSpec] = &[
    ExampleSpec {
        package: "hello",
        route_class: ChangeClass::RustRouteEditHello,
        route_file: "src/main.rs",
        route_text: "Welcome to Autumn!",
        route: "/",
    },
    ExampleSpec {
        package: "todo-app",
        route_class: ChangeClass::RustRouteEditDb,
        route_file: "src/routes/todos.rs",
        route_text: "Built with ",
        route: "/todos",
    },
];

/// The asset that the static asset edit writes, from the app directory.
pub const ASSET_FILE: &str = "static/dev-loop-bench.txt";
/// The URL of [`ASSET_FILE`].
pub const ASSET_URL: &str = "/static/dev-loop-bench.txt";
/// The Tailwind input that `autumn dev` compiles.
pub const TAILWIND_INPUT: &str = "static/css/input.css";
/// The URL of the stylesheet that Tailwind writes.
pub const STYLESHEET_URL: &str = "/static/css/autumn.css";
/// The directory that the copy adds to `[dev] watch_dirs`.
pub const WATCH_DIR: &str = "dev-loop-bench";
/// The file in [`WATCH_DIR`] that the watch-dir edit writes.
pub const WATCH_FILE: &str = "dev-loop-bench/data.txt";
/// A Tailwind input for an example that has none.
pub const DEFAULT_TAILWIND_INPUT: &str = "@import \"tailwindcss\";\n";

/// The spec of the example whose `Cargo.toml` is `manifest`.
///
/// # Errors
///
/// The manifest does not parse, or no spec has its package name.
pub fn example_spec(manifest: &Table) -> Result<ExampleSpec, String> {
    let name = manifest
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(Value::as_str)
        .ok_or("the example's Cargo.toml has no package name")?;
    EXAMPLES
        .iter()
        .find(|spec| spec.package == name)
        .copied()
        .ok_or_else(|| {
            let known: Vec<_> = EXAMPLES.iter().map(|spec| spec.package).collect();
            format!(
                "`{name}` has no route edit to measure; use one of: {}",
                known.join(", ")
            )
        })
}

/// The classes that a run measures for `spec`, in the order of the report.
pub const fn measured_classes(spec: &ExampleSpec) -> [ChangeClass; 6] {
    [
        ChangeClass::InitialBoot,
        spec.route_class,
        ChangeClass::CssTailwind,
        ChangeClass::StaticAsset,
        ChangeClass::ConfigEdit,
        ChangeClass::WatchDirEdit,
    ]
}

/// Turn a workspace member's manifest into one that builds outside the
/// workspace.
///
/// Inherited keys take their value from the root manifest, relative paths
/// become absolute, and the root's profiles, resolver and patches come along,
/// so the copy compiles as the example does. The parts that only tests need
/// are left out.
///
/// # Errors
///
/// A key inherits a value that the root manifest does not have.
pub fn standalone_manifest(
    member: &Table,
    root: &Table,
    member_dir: &Path,
    root_dir: &Path,
) -> Result<Table, String> {
    let root_workspace = root
        .get("workspace")
        .and_then(Value::as_table)
        .ok_or("the root Cargo.toml has no [workspace]")?;
    let mut manifest = member.clone();
    for unused in ["dev-dependencies", "test", "bench", "example", "lints"] {
        manifest.remove(unused);
    }

    if let Some(package) = manifest.get_mut("package").and_then(Value::as_table_mut) {
        let inherited = root_workspace.get("package").and_then(Value::as_table);
        for (key, value) in package.iter_mut() {
            if inherits(value) {
                *value = inherited
                    .and_then(|table| table.get(key))
                    .cloned()
                    .ok_or_else(|| format!("the workspace has no package.{key}"))?;
            }
        }
    }

    let workspace_deps = root_workspace.get("dependencies").and_then(Value::as_table);
    let mut resolve = |dependencies: &mut Table| -> Result<(), String> {
        for (name, dependency) in dependencies.iter_mut() {
            if inherits(dependency) {
                let base = workspace_deps
                    .and_then(|table| table.get(name))
                    .ok_or_else(|| format!("the workspace has no dependency {name}"))?;
                *dependency = inherited_dependency(base, dependency, root_dir);
            } else {
                make_path_absolute(dependency, member_dir);
            }
        }
        Ok(())
    };
    for_each_dependency_table(&mut manifest, &mut resolve)?;

    let mut workspace = Table::new();
    if let Some(resolver) = root_workspace.get("resolver") {
        workspace.insert("resolver".to_owned(), resolver.clone());
    }
    manifest.insert("workspace".to_owned(), Value::Table(workspace));

    if let Some(profile) = root.get("profile") {
        manifest.insert("profile".to_owned(), profile.clone());
    }
    if let Some(mut patch) = root.get("patch").cloned() {
        for registry in values_of(Some(&mut patch)) {
            for source in values_of(Some(registry)) {
                make_path_absolute(source, root_dir);
            }
        }
        manifest.insert("patch".to_owned(), patch);
    }
    Ok(manifest)
}

/// Whether a manifest value is `{ workspace = true, … }`.
fn inherits(value: &Value) -> bool {
    value.get("workspace").and_then(Value::as_bool) == Some(true)
}

/// The values of a table. Empty when `value` is not a table.
fn values_of(value: Option<&mut Value>) -> impl Iterator<Item = &mut Value> {
    value
        .and_then(Value::as_table_mut)
        .into_iter()
        .flat_map(|table| table.iter_mut().map(|(_, value)| value))
}

/// Run `resolve` on the normal and build dependencies, also the ones of a
/// `[target.…]` table.
fn for_each_dependency_table(
    manifest: &mut Table,
    resolve: &mut dyn FnMut(&mut Table) -> Result<(), String>,
) -> Result<(), String> {
    for kind in ["dependencies", "build-dependencies"] {
        if let Some(table) = manifest.get_mut(kind).and_then(Value::as_table_mut) {
            resolve(table)?;
        }
    }
    for target in values_of(manifest.get_mut("target")) {
        if let Some(target) = target.as_table_mut() {
            target.remove("dev-dependencies");
            for_each_dependency_table(target, resolve)?;
        }
    }
    Ok(())
}

/// The workspace's dependency `base`, with the member's own keys added.
/// Features add up, as they do in Cargo.
fn inherited_dependency(base: &Value, member: &Value, root_dir: &Path) -> Value {
    let mut merged = match base {
        Value::Table(table) => table.clone(),
        version => Table::from_iter([("version".to_owned(), version.clone())]),
    };
    for (key, value) in member.as_table().into_iter().flatten() {
        match (key.as_str(), value) {
            ("workspace", _) => {}
            ("features", Value::Array(added)) => {
                let features = merged
                    .entry("features")
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(features) = features.as_array_mut() {
                    features.extend(added.iter().cloned());
                }
            }
            _ => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    let mut merged = Value::Table(merged);
    make_path_absolute(&mut merged, root_dir);
    merged
}

/// Make the `path` of a dependency absolute. `base` is the directory of the
/// manifest that names it.
fn make_path_absolute(dependency: &mut Value, base: &Path) {
    if let Some(Value::String(path)) = dependency.get_mut("path") {
        *path = base.join(&*path).display().to_string();
    }
}

/// `autumn.toml` with [`WATCH_DIR`] added to `[dev] watch_dirs`.
///
/// # Errors
///
/// The file does not parse, or `dev` or `watch_dirs` has the wrong type.
pub fn with_watch_dir(autumn_toml: &str) -> Result<String, String> {
    let mut document: toml_edit::DocumentMut = autumn_toml
        .parse()
        .map_err(|e| format!("autumn.toml does not parse: {e}"))?;
    document
        .entry("dev")
        .or_insert_with(toml_edit::table)
        .as_table_like_mut()
        .ok_or("`dev` in autumn.toml is not a table")?
        .entry("watch_dirs")
        .or_insert_with(|| toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or("`dev.watch_dirs` in autumn.toml is not an array")?
        .push(WATCH_DIR);
    Ok(document.to_string())
}

/// The text that edit number `n` makes visible. No edit number is the start of
/// another one's marker, so an old page never passes for a new one.
pub fn marker(n: u32) -> String {
    format!("dev-loop-bench-{n}-end")
}

/// The route source with `marker` after the text that the page shows.
///
/// # Errors
///
/// The source does not contain the text.
pub fn edit_route(source: &str, spec: &ExampleSpec, marker: &str) -> Result<String, String> {
    if !source.contains(spec.route_text) {
        return Err(format!(
            "{} does not contain {:?}",
            spec.route_file, spec.route_text
        ));
    }
    let edited = format!("{}{marker}", spec.route_text);
    Ok(source.replacen(spec.route_text, &edited, 1))
}

/// The Tailwind input with a rule for the class `marker`.
pub fn edit_css(input: &str, marker: &str) -> String {
    format!("{input}\n.{marker} {{ color: red; }}\n")
}

/// `autumn.toml` with a comment. It restarts the server and changes no setting.
pub fn edit_config(autumn_toml: &str, marker: &str) -> String {
    format!("{autumn_toml}\n# {marker}\n")
}

/// The dev server's live-reload state, as `/__autumn/live-reload` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReloadState {
    /// Goes up by one each time `autumn dev` tells the browser to reload.
    pub version: u64,
    /// The last build failed, and the page shows the error overlay.
    pub build_failed: bool,
}

/// Parse the body of the live-reload endpoint.
pub fn parse_reload_state(body: &str) -> Option<ReloadState> {
    let state: serde_json::Value = serde_json::from_str(body).ok()?;
    Some(ReloadState {
        version: state.get("version")?.as_u64()?,
        build_failed: state.get("build_error").is_some_and(|e| !e.is_null()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("repo root")
    }

    fn table(text: &str) -> Table {
        text.parse().expect("valid TOML")
    }

    #[test]
    fn each_example_shows_the_text_that_the_route_edit_changes() {
        for spec in EXAMPLES {
            let dir = repo_root().join("examples").join(spec.package);
            let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).expect("manifest");
            assert_eq!(example_spec(&table(&manifest)).as_ref(), Ok(spec));

            let source = std::fs::read_to_string(dir.join(spec.route_file)).expect("source");
            let edited = edit_route(&source, spec, &marker(1)).expect("the text is there");
            assert_eq!(edited.matches(&marker(1)).count(), 1);
            let edited_line = edited
                .lines()
                .find(|line| line.contains(&marker(1)))
                .expect("an edited line");
            assert!(
                !edited_line.trim_start().starts_with("//"),
                "{}: the edit must change the page, not a comment",
                spec.package
            );
        }
    }

    #[test]
    fn an_example_with_no_spec_is_refused_with_the_known_ones() {
        let error = example_spec(&table("[package]\nname = \"blog\"\n")).expect_err("no spec");
        assert!(error.contains("`blog`"), "{error}");
        assert!(error.contains("hello, todo-app"), "{error}");
        assert!(example_spec(&Table::new()).is_err());
    }

    #[test]
    fn a_route_edit_fails_when_the_text_is_gone() {
        assert!(edit_route("fn main() {}", &EXAMPLES[0], "m").is_err());
    }

    #[test]
    fn a_member_manifest_builds_outside_the_workspace() {
        let root = table(
            r#"
            [workspace]
            members = ["app"]
            resolver = "3"
            [workspace.package]
            edition = "2024"
            [workspace.dependencies]
            serde = { version = "1", features = ["derive"] }
            http = "1"
            shared = { path = "crates/shared" }
            [profile.dev]
            debug = 1
            [patch.crates-io]
            autumn-web = { path = "crates/autumn-web" }
            "#,
        );
        let member = table(
            r#"
            [package]
            name = "app"
            edition = { workspace = true }
            [dependencies]
            autumn-web = { path = "../crates/autumn-web", features = ["mcp"] }
            serde = { workspace = true, features = ["rc"], optional = true }
            http = { workspace = true }
            [build-dependencies]
            shared = { workspace = true }
            [dev-dependencies]
            helper = { path = "../helper" }
            [target.'cfg(unix)'.dependencies]
            nix = { path = "../nix" }
            [target.'cfg(unix)'.dev-dependencies]
            helper = { workspace = true }
            [[test]]
            name = "smoke"
            [lints]
            workspace = true
            "#,
        );
        let manifest =
            standalone_manifest(&member, &root, Path::new("/repo/app"), Path::new("/repo"))
                .expect("resolves");

        let expected_path =
            |base: &str, path: &str| Path::new(base).join(path).display().to_string();
        let path_of = |value: &Value| value["path"].as_str().map(str::to_owned);
        assert_eq!(manifest["package"]["edition"].as_str(), Some("2024"));
        let dependencies = &manifest["dependencies"];
        assert_eq!(
            path_of(&dependencies["autumn-web"]),
            Some(expected_path("/repo/app", "../crates/autumn-web"))
        );
        assert_eq!(
            dependencies["serde"],
            Value::Table(table(
                "version = \"1\"\nfeatures = [\"derive\", \"rc\"]\noptional = true"
            ))
        );
        assert_eq!(dependencies["http"]["version"].as_str(), Some("1"));
        assert_eq!(
            path_of(&manifest["build-dependencies"]["shared"]),
            Some(expected_path("/repo", "crates/shared"))
        );
        assert_eq!(
            path_of(&manifest["target"]["cfg(unix)"]["dependencies"]["nix"]),
            Some(expected_path("/repo/app", "../nix"))
        );
        assert_eq!(
            path_of(&manifest["patch"]["crates-io"]["autumn-web"]),
            Some(expected_path("/repo", "crates/autumn-web"))
        );
        assert_eq!(
            manifest["workspace"],
            Value::Table(table("resolver = \"3\""))
        );
        assert_eq!(manifest["profile"], root["profile"]);
        for gone in ["dev-dependencies", "test", "lints"] {
            assert!(!manifest.contains_key(gone), "{gone}");
        }
        assert!(
            manifest["target"]["cfg(unix)"]
                .get("dev-dependencies")
                .is_none()
        );
    }

    #[test]
    fn a_missing_workspace_value_is_an_error() {
        let root = table("[workspace]\n");
        for member in [
            "[dependencies]\nserde = { workspace = true }",
            "[package]\nname = \"a\"\nversion = { workspace = true }",
        ] {
            let dir = Path::new("/repo");
            assert!(standalone_manifest(&table(member), &root, dir, dir).is_err());
        }
        let dir = Path::new("/repo");
        assert!(standalone_manifest(&Table::new(), &Table::new(), dir, dir).is_err());
    }

    #[test]
    fn the_watch_dir_joins_the_ones_in_autumn_toml() {
        let watch_dirs = |text: &str| {
            let toml = with_watch_dir(text).expect("edits");
            table(&toml)["dev"]["watch_dirs"].clone()
        };
        let only = Value::Array(vec![Value::String(WATCH_DIR.to_owned())]);
        assert_eq!(watch_dirs(""), only);
        assert_eq!(watch_dirs("[server]\nport = 3000\n"), only);
        let both = watch_dirs("[dev]\nwatch_dirs = [\"content\"]\n");
        assert_eq!(both.as_array().map(Vec::len), Some(2));

        assert!(with_watch_dir("dev = 1\n").is_err());
        assert!(with_watch_dir("[dev]\nwatch_dirs = 1\n").is_err());
        assert!(with_watch_dir("[dev\n").is_err());
    }

    #[test]
    fn no_marker_contains_another() {
        assert!(!marker(11).contains(&marker(1)));
        assert!(!marker(1).contains(&marker(11)));
    }

    #[test]
    fn the_css_and_config_edits_keep_the_original() {
        let css = edit_css(DEFAULT_TAILWIND_INPUT, &marker(2));
        assert!(css.starts_with(DEFAULT_TAILWIND_INPUT));
        assert!(css.contains(".dev-loop-bench-2-end {"));

        let config = "[server]\nport = 3000";
        let edited = edit_config(config, &marker(2));
        assert_eq!(
            table(&edited),
            table(config),
            "a comment changes no setting"
        );
        assert_ne!(edited, config);
    }

    #[test]
    fn the_reload_state_shows_the_version_and_a_failed_build() {
        assert_eq!(
            parse_reload_state(r#"{"version":3,"kind":"full"}"#),
            Some(ReloadState {
                version: 3,
                build_failed: false
            })
        );
        assert_eq!(
            parse_reload_state(r#"{"version":4,"kind":"full","build_error":{"stale":true}}"#),
            Some(ReloadState {
                version: 4,
                build_failed: true
            })
        );
        assert_eq!(parse_reload_state("not json"), None);
        assert_eq!(parse_reload_state("{}"), None);
    }

    #[test]
    fn a_run_measures_the_route_class_of_the_example() {
        assert!(measured_classes(&EXAMPLES[0]).contains(&ChangeClass::RustRouteEditHello));
        assert!(measured_classes(&EXAMPLES[1]).contains(&ChangeClass::RustRouteEditDb));
    }
}
