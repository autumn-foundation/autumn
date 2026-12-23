//! `autumn dev --ui` and `autumn dev --with-ui`: the app's UI preview in the
//! dev loop.
//!
//! A UI crate depends on `autumn-ui` only. Its binary calls
//! `autumn_ui::preview::run(catalogue())`. The loop builds that binary,
//! starts it with the app's `static/` directory, plugin assets, policy and
//! live-reload state, and rebuilds and restarts it on each save. `--ui` runs
//! only the preview. `--with-ui` runs the app and the preview side by side.

// This module still calls `process::exit`. Return errors to `main` instead,
// then remove this line.
#![allow(clippy::exit)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use autumn_ui::preview::{
    ADDR_ENV, CSP_ENV, DEFAULT_ADDR, PLUGIN_ASSETS_ENV, RELOAD_STATE_ENV, STATIC_DIR_ENV,
};
use serde::Deserialize;

use super::{BuildDiagnostic, ChangePlan, DevReloadState, ReloadKind};

/// Which processes `autumn dev` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMode {
    /// The app only.
    Off,
    /// The UI preview only (`--ui`).
    Only,
    /// The app and the UI preview (`--with-ui`).
    Alongside,
}

impl UiMode {
    /// The mode for the `--ui` and `--with-ui` flags.
    #[must_use]
    pub const fn from_flags(ui: bool, with_ui: bool) -> Self {
        match (ui, with_ui) {
            (true, _) => Self::Only,
            (false, true) => Self::Alongside,
            (false, false) => Self::Off,
        }
    }

    /// Whether the loop runs the app.
    pub const fn runs_app(self) -> bool {
        !matches!(self, Self::Only)
    }
}

/// The parts of `autumn.toml` the preview uses.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct UiSettings {
    /// `[dev] ui_package`.
    pub package: Option<String>,
    /// `[dev] ui_addr`.
    pub addr: Option<String>,
    /// `[dev] ui_features`.
    pub features: Vec<String>,
    /// `[dev.ui_plugin_assets]`: namespace to directory.
    pub plugin_assets: BTreeMap<String, String>,
    /// `[security.headers] content_security_policy`.
    pub csp: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct TomlSlice {
    #[serde(default)]
    dev: super::DevConfig,
    #[serde(default)]
    security: SecuritySlice,
}

#[derive(Debug, Default, Deserialize)]
struct SecuritySlice {
    #[serde(default)]
    headers: HeadersSlice,
}

#[derive(Debug, Default, Deserialize)]
struct HeadersSlice {
    content_security_policy: Option<String>,
}

impl UiSettings {
    /// Read the settings from `autumn.toml` text.
    ///
    /// # Errors
    ///
    /// Returns the parse error for text that is not valid TOML or has a key
    /// of the wrong type.
    pub fn parse(toml_str: &str) -> Result<Self, toml::de::Error> {
        let slice: TomlSlice = toml::from_str(toml_str)?;
        Ok(Self {
            package: slice.dev.ui_package,
            addr: slice.dev.ui_addr,
            features: slice.dev.ui_features,
            plugin_assets: slice.dev.ui_plugin_assets,
            csp: slice.security.headers.content_security_policy,
        })
    }

    /// Read the settings from `path`. A missing file gives the defaults.
    /// A file that does not parse gives the defaults and a warning.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&text).unwrap_or_else(|error| {
            eprintln!(
                "  Warning: UI preview settings in {} not read: {error}",
                path.display()
            );
            Self::default()
        })
    }
}

/// The names of the workspace members in `cargo metadata --no-deps` output.
pub(super) fn member_names(metadata: &serde_json::Value) -> Vec<String> {
    metadata["packages"]
        .as_array()
        .map(|packages| {
            packages
                .iter()
                .filter_map(|p| p["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The name of the package whose manifest is in `dir`.
pub(super) fn package_in(metadata: &serde_json::Value, dir: &Path) -> Option<String> {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    metadata["packages"].as_array()?.iter().find_map(|p| {
        let manifest = Path::new(p["manifest_path"].as_str()?);
        let parent = manifest.parent()?;
        let parent = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        (parent == dir).then(|| p["name"].as_str().map(str::to_owned))?
    })
}

/// The manifest directory of package `name`.
pub(super) fn package_dir(metadata: &serde_json::Value, name: &str) -> Option<PathBuf> {
    metadata["packages"].as_array()?.iter().find_map(|p| {
        if p["name"].as_str() != Some(name) {
            return None;
        }
        Path::new(p["manifest_path"].as_str()?)
            .parent()
            .map(Path::to_path_buf)
    })
}

/// The UI crate: `configured` if set, else `<app>-ui`, else the one member
/// whose name ends in `-ui`.
///
/// # Errors
///
/// Returns a message for the user when no member fits, or when more than one
/// `-ui` member fits and none is configured.
pub(super) fn resolve_package(
    configured: Option<&str>,
    app: Option<&str>,
    members: &[String],
) -> Result<String, String> {
    let has = |name: &str| members.iter().any(|m| m == name);
    if let Some(name) = configured {
        return if has(name) {
            Ok(name.to_owned())
        } else {
            Err(format!(
                "[dev] ui_package names `{name}`, which is not a workspace member"
            ))
        };
    }
    if let Some(app) = app {
        let name = format!("{app}-ui");
        if has(&name) {
            return Ok(name);
        }
    }
    let candidates: Vec<&String> = members.iter().filter(|m| m.ends_with("-ui")).collect();
    match candidates.as_slice() {
        [only] => Ok((*only).clone()),
        [] => Err(
            "no UI crate found: add a `<app>-ui` workspace member, or set `ui_package` under [dev] in autumn.toml"
                .to_owned(),
        ),
        many => Err(format!(
            "more than one UI crate ({}): set `ui_package` under [dev] in autumn.toml",
            many.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The environment for the preview process. Relative plugin directories are
/// read from `app_dir`, where `autumn.toml` is.
pub(super) fn preview_env(
    settings: &UiSettings,
    app_dir: &Path,
    reload_state: Option<&Path>,
) -> Vec<(&'static str, String)> {
    let mut env = vec![(
        ADDR_ENV,
        settings
            .addr
            .clone()
            .unwrap_or_else(|| DEFAULT_ADDR.to_owned()),
    )];
    let static_dir = app_dir.join("static");
    if static_dir.is_dir() {
        env.push((STATIC_DIR_ENV, static_dir.display().to_string()));
    }
    if !settings.plugin_assets.is_empty() {
        let lines: Vec<String> = settings
            .plugin_assets
            .iter()
            .map(|(namespace, dir)| format!("{namespace}={}", app_dir.join(dir).display()))
            .collect();
        env.push((PLUGIN_ASSETS_ENV, lines.join("\n")));
    }
    if let Some(policy) = &settings.csp {
        env.push((CSP_ENV, policy.clone()));
    }
    if let Some(path) = reload_state {
        env.push((RELOAD_STATE_ENV, path.display().to_string()));
    }
    env
}

/// The `cargo build` command for the UI crate `package` with `features`.
fn build_command(package: &str, features: &[String]) -> Command {
    let mut command = super::build_cargo_command(Some(package), false);
    if !features.is_empty() {
        command.args(["--features", &features.join(",")]);
    }
    command
}

/// The preview environment from the app's `autumn.toml` as it is now.
pub(super) fn current_env(
    app_dir: &Path,
    reload_state: Option<&Path>,
) -> Vec<(&'static str, String)> {
    let settings = UiSettings::load(&app_dir.join(super::AUTUMN_TOML));
    preview_env(&settings, app_dir, reload_state)
}

/// The UI preview process and how to rebuild it.
#[derive(Debug)]
pub(super) struct UiPreview {
    mode: UiMode,
    package: String,
    dir: Option<PathBuf>,
    binary: PathBuf,
    app_dir: PathBuf,
    reload_state: Option<PathBuf>,
    child: Option<Child>,
    /// The features of the last build. `None` when it failed or there is none.
    built_features: Option<Vec<String>>,
}

impl UiPreview {
    /// Find the UI crate for the app in `app_dir` (or `app_package`) and its
    /// binary. Exits with a message when there is none.
    pub fn resolve(
        mode: UiMode,
        app_package: Option<&str>,
        app_dir: &Path,
        reload_state: Option<&Path>,
    ) -> Self {
        let settings = UiSettings::load(&app_dir.join(super::AUTUMN_TOML));
        let metadata = super::cargo_metadata();
        let app = app_package
            .map(str::to_owned)
            .or_else(|| package_in(&metadata, app_dir));
        let package = resolve_package(
            settings.package.as_deref(),
            app.as_deref(),
            &member_names(&metadata),
        )
        .unwrap_or_else(|message| {
            eprintln!("\u{2717} {message}");
            std::process::exit(1);
        });
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let binary = super::resolve_binary_from_metadata(&metadata, Some(&package), &cwd)
            .unwrap_or_else(|message| {
                eprintln!("\u{2717} {message}");
                eprintln!(
                    "  Hint: give `{package}` a binary that calls `autumn_ui::preview::run(catalogue())`"
                );
                std::process::exit(1);
            });
        Self {
            mode,
            dir: package_dir(&metadata, &package),
            package,
            binary,
            app_dir: app_dir.to_path_buf(),
            reload_state: reload_state.map(Path::to_path_buf),
            child: None,
            built_features: None,
        }
    }

    /// `[dev] ui_features` in the app's `autumn.toml` as it is now.
    fn current_features(&self) -> Vec<String> {
        UiSettings::load(&self.app_dir.join(super::AUTUMN_TOML)).features
    }

    /// Whether `plan` needs a build: a Rust change, or a config change when
    /// the last build failed or did not use the current `ui_features`.
    fn needs_build(&self, plan: ChangePlan) -> bool {
        plan.build
            || (plan.restart
                && self.built_features.as_deref() != Some(self.current_features().as_slice()))
    }

    /// Whether the app runs beside the preview.
    pub const fn runs_app(&self) -> bool {
        self.mode.runs_app()
    }

    /// Write the app's stylesheet with Tailwind, from the app directory.
    /// Does nothing when the app has no Tailwind input. True when it wrote it.
    pub fn tailwind_build(&self) -> bool {
        self.app_dir.join(super::TAILWIND_INPUT).is_file() && super::tailwind_build(&self.app_dir)
    }

    /// The UI crate's directory, to watch.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Build the preview binary with the current `[dev] ui_features`.
    ///
    /// # Errors
    ///
    /// Returns the compiler errors when the build fails.
    pub fn build(&mut self) -> Result<(), Vec<BuildDiagnostic>> {
        eprintln!("  UI preview: {}", self.package);
        let features = self.current_features();
        match super::cargo_build_capturing(build_command(&self.package, &features)) {
            (true, _) => {
                self.built_features = Some(features);
                Ok(())
            }
            (false, diagnostics) => {
                // The next config save must build, also when it restores the
                // features of the last good build. Only a build clears the error.
                self.built_features = None;
                Err(diagnostics)
            }
        }
    }

    /// Start the preview. Returns whether it started.
    pub fn start(&mut self) -> bool {
        // Cargo reports the real path after a build, under `build.target` too.
        let binary = crate::built_artifact::prefer_built(self.binary.clone());
        // Read `autumn.toml` again, so a config save takes effect on restart.
        let env = current_env(&self.app_dir, self.reload_state.as_deref());
        let mut command = Command::new(&binary);
        command
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        match command.spawn() {
            Ok(child) => {
                self.child = Some(child);
                true
            }
            Err(e) => {
                eprintln!("  \u{2717} Failed to start {}: {e}", binary.display());
                if e.kind() == std::io::ErrorKind::NotFound {
                    eprintln!(
                        "  Hint: if the binary has `required-features`, set `ui_features` under [dev] in autumn.toml"
                    );
                }
                false
            }
        }
    }

    /// Stop the preview. It holds no state, so a kill is enough.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Whether a preview process is running.
    pub const fn is_running(&self) -> bool {
        self.child.is_some()
    }

    /// Rebuild and restart. A failed build leaves the old preview up, except
    /// on Windows, where the running binary cannot be replaced.
    ///
    /// # Errors
    ///
    /// Returns the compiler errors when the build fails.
    pub fn rebuild(&mut self) -> Result<(), Vec<BuildDiagnostic>> {
        if cfg!(windows) {
            self.stop();
        }
        self.build()?;
        self.stop();
        self.start();
        Ok(())
    }

    /// Restart with no build.
    pub fn restart(&mut self) {
        self.stop();
        self.start();
    }
}

impl Drop for UiPreview {
    fn drop(&mut self) {
        self.stop();
    }
}

fn report(result: Result<(), String>) {
    if let Err(error) = result {
        eprintln!("  Warning: live reload signal failed: {error}");
    }
}

/// Find the preview for `mode`, or `None` for [`UiMode::Off`]. Exits with a
/// message when there is no UI crate, so call it before the app starts.
pub(super) fn resolve(
    mode: UiMode,
    app_package: Option<&str>,
    app_dir: &Path,
    reload_state: Option<&Path>,
) -> Option<UiPreview> {
    (mode != UiMode::Off).then(|| UiPreview::resolve(mode, app_package, app_dir, reload_state))
}

/// Build and start `preview`. A failed first build shows in the overlay.
pub(super) fn start(
    preview: Option<UiPreview>,
    mut reload_state: Option<&mut DevReloadState>,
) -> Option<UiPreview> {
    let mut preview = preview?;
    match preview.build() {
        Ok(()) => {
            preview.start();
        }
        Err(diagnostics) => {
            eprintln!("\u{2717} Initial UI build failed. Fix errors and save to retry.\n");
            if let Some(state) = reload_state.as_mut() {
                report(state.signal_ui_build_error(diagnostics, false));
            }
        }
    }
    Some(preview)
}

/// Apply `plan` when only the preview runs: rebuild on a Rust change or a
/// changed `ui_features`, restart on a config change, run Tailwind on a CSS change, and signal the
/// page.
pub(super) fn execute_only(
    plan: ChangePlan,
    ui: &mut UiPreview,
    mut reload_state: Option<&mut DevReloadState>,
) {
    if ui.needs_build(plan) {
        // The app's build script compiles the CSS, and no app builds here. A
        // markup edit can use a new class, so every UI build runs Tailwind.
        ui.tailwind_build();
        match ui.rebuild() {
            Ok(()) => {
                if let Some(state) = reload_state.as_mut() {
                    report(state.signal_ui_build_success());
                }
            }
            Err(diagnostics) => {
                eprintln!("  \u{2717} UI build failed. Waiting for changes...\n");
                if let Some(state) = reload_state.as_mut() {
                    report(state.signal_ui_build_error(diagnostics, ui.is_running()));
                }
            }
        }
        return;
    }
    let mut applied = if plan.tailwind && ui.tailwind_build() {
        ReloadKind::Css
    } else {
        ReloadKind::None
    };
    if plan.restart {
        ui.restart();
        applied = ReloadKind::Full;
    } else if plan.reload == ReloadKind::Full {
        applied = ReloadKind::Full;
    }
    if let Some(state) = reload_state {
        report(state.signal(applied));
    }
}

/// Apply the preview's half of `plan` when the app runs too, before the
/// app's half. The app's half signals the page. Returns the result of the
/// preview build, or `None` when `plan` needs none.
pub(super) fn execute_alongside(
    plan: ChangePlan,
    ui: &mut UiPreview,
) -> Option<Result<(), Vec<BuildDiagnostic>>> {
    if ui.needs_build(plan) {
        // The app's build script does not watch the UI crate, so a new class
        // in its markup needs Tailwind here.
        ui.tailwind_build();
        let result = ui.rebuild();
        if result.is_err() {
            eprintln!("  \u{2717} UI build failed.");
        }
        return Some(result);
    }
    if plan.restart {
        ui.restart();
    }
    None
}

/// Show the preview build's `result` in the overlay, after the app's half of
/// the plan. A green build signals only when it clears an error, because the
/// app's half already reloaded the page.
pub(super) fn report_alongside(
    result: Result<(), Vec<BuildDiagnostic>>,
    running: bool,
    state: &mut DevReloadState,
) {
    match result {
        Err(diagnostics) => report(state.signal_ui_build_error(diagnostics, running)),
        Ok(()) if state.ui_build_error.is_some() => report(state.signal_ui_build_success()),
        Ok(()) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn flags_choose_the_mode() {
        assert_eq!(UiMode::from_flags(false, false), UiMode::Off);
        assert_eq!(UiMode::from_flags(true, false), UiMode::Only);
        assert_eq!(UiMode::from_flags(false, true), UiMode::Alongside);
        assert!(UiMode::Off.runs_app());
        assert!(UiMode::Alongside.runs_app());
        assert!(!UiMode::Only.runs_app());
    }

    #[test]
    fn settings_come_from_dev_and_security_headers() {
        let settings = UiSettings::parse(
            r#"
[dev]
watch_dirs = ["views"]
ui_package = "shop-ui"
ui_addr = "127.0.0.1:9000"
ui_features = ["preview", "icons"]

[dev.ui_plugin_assets]
motion = "plugins/motion/assets"

[security.headers]
content_security_policy = "default-src 'self'"
"#,
        )
        .unwrap();
        assert_eq!(settings.package.as_deref(), Some("shop-ui"));
        assert_eq!(settings.addr.as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(settings.features, names(&["preview", "icons"]));
        assert_eq!(
            settings.plugin_assets.get("motion").map(String::as_str),
            Some("plugins/motion/assets")
        );
        assert_eq!(settings.csp.as_deref(), Some("default-src 'self'"));
    }

    #[test]
    fn missing_sections_give_the_defaults() {
        assert_eq!(
            UiSettings::parse("[server]\nport = 3000\n").unwrap(),
            UiSettings::default()
        );
        assert!(UiSettings::parse("[dev]\nui_package = 3\n").is_err());
        let tmp = tempfile::TempDir::new().unwrap();
        assert_eq!(
            UiSettings::load(&tmp.path().join("autumn.toml")),
            UiSettings::default()
        );
    }

    #[test]
    fn the_build_passes_the_ui_features() {
        let args = |features: &[&str]| -> Vec<String> {
            build_command("shop-ui", &names(features))
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(args(&[]), ["build", "-p", "shop-ui"]);
        assert_eq!(
            args(&["preview", "icons"]),
            ["build", "-p", "shop-ui", "--features", "preview,icons"]
        );
    }

    #[test]
    fn a_config_change_builds_only_when_ui_features_changed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let toml = tmp.path().join("autumn.toml");
        let mut preview = preview_over(UiMode::Only, tmp.path().join("none"), tmp.path());
        let config = ChangePlan {
            restart: true,
            ..ChangePlan::default()
        };
        assert!(!preview.needs_build(config), "no features, as built");

        std::fs::write(&toml, "[dev]\nui_features = [\"preview\"]\n").unwrap();
        assert!(preview.needs_build(config), "a new feature");
        assert!(!preview.needs_build(ChangePlan::default()));

        preview.built_features = Some(names(&["preview"]));
        assert!(!preview.needs_build(config), "the same feature");

        // The workspace has no `shop-ui` package, so this build fails.
        assert!(preview.build().is_err());
        assert!(preview.needs_build(config), "the last build failed");
    }

    #[test]
    fn the_configured_package_wins() {
        let members = names(&["shop", "shop-ui", "admin-ui"]);
        assert_eq!(
            resolve_package(Some("admin-ui"), Some("shop"), &members).unwrap(),
            "admin-ui"
        );
        let error = resolve_package(Some("nope"), Some("shop"), &members).unwrap_err();
        assert!(error.contains("`nope`"), "{error}");
    }

    #[test]
    fn the_app_name_then_the_only_ui_member() {
        let members = names(&["shop", "shop-ui", "admin-ui"]);
        assert_eq!(
            resolve_package(None, Some("shop"), &members).unwrap(),
            "shop-ui"
        );
        let error = resolve_package(None, Some("blog"), &members).unwrap_err();
        assert!(error.contains("shop-ui, admin-ui"), "{error}");
        assert_eq!(
            resolve_package(None, None, &names(&["shop", "views-ui"])).unwrap(),
            "views-ui"
        );
        let error = resolve_package(None, Some("shop"), &names(&["shop"])).unwrap_err();
        assert!(error.contains("ui_package"), "{error}");
    }

    #[test]
    fn metadata_gives_members_and_the_package_in_a_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().join("shop");
        let ui = tmp.path().join("shop-ui");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&ui).unwrap();
        let metadata = serde_json::json!({
            "packages": [
                { "name": "shop", "manifest_path": app.join("Cargo.toml") },
                { "name": "shop-ui", "manifest_path": ui.join("Cargo.toml") },
            ]
        });
        assert_eq!(member_names(&metadata), names(&["shop", "shop-ui"]));
        assert_eq!(package_in(&metadata, &app).as_deref(), Some("shop"));
        assert_eq!(package_in(&metadata, tmp.path()), None);
        assert_eq!(package_dir(&metadata, "shop-ui"), Some(ui));
        assert_eq!(package_dir(&metadata, "nope"), None);
    }

    #[test]
    fn the_preview_gets_the_app_static_dir_plugins_policy_and_reload_state() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("static")).unwrap();
        let mut settings = UiSettings {
            csp: Some("default-src 'self'".to_owned()),
            ..UiSettings::default()
        };
        settings
            .plugin_assets
            .insert("motion".to_owned(), "plugins/motion".to_owned());
        settings
            .plugin_assets
            .insert("maps".to_owned(), "plugins/maps".to_owned());
        let state = tmp.path().join("live-reload.json");
        let env = preview_env(&settings, tmp.path(), Some(&state));
        let get = |key: &str| env.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
        assert_eq!(get(ADDR_ENV).as_deref(), Some(DEFAULT_ADDR));
        assert_eq!(
            get(STATIC_DIR_ENV),
            Some(tmp.path().join("static").display().to_string())
        );
        assert_eq!(
            get(PLUGIN_ASSETS_ENV),
            Some(format!(
                "maps={}\nmotion={}",
                tmp.path().join("plugins/maps").display(),
                tmp.path().join("plugins/motion").display()
            ))
        );
        assert_eq!(get(CSP_ENV).as_deref(), Some("default-src 'self'"));
        assert_eq!(get(RELOAD_STATE_ENV), Some(state.display().to_string()));
    }

    #[test]
    fn each_start_reads_the_current_autumn_toml() {
        let tmp = tempfile::TempDir::new().unwrap();
        let toml = tmp.path().join("autumn.toml");
        std::fs::write(&toml, "[dev]\nui_addr = \"127.0.0.1:9001\"\n").unwrap();
        let before = current_env(tmp.path(), None);
        std::fs::write(
            &toml,
            "[dev]\nui_addr = \"127.0.0.1:9002\"\n[security.headers]\ncontent_security_policy = \"default-src 'none'\"\n",
        )
        .unwrap();
        let after = current_env(tmp.path(), None);
        assert_eq!(before, vec![(ADDR_ENV, "127.0.0.1:9001".to_owned())]);
        assert_eq!(
            after,
            vec![
                (ADDR_ENV, "127.0.0.1:9002".to_owned()),
                (CSP_ENV, "default-src 'none'".to_owned()),
            ]
        );
    }

    #[test]
    fn no_static_dir_plugins_or_policy_sets_only_the_address() {
        let tmp = tempfile::TempDir::new().unwrap();
        let settings = UiSettings {
            addr: Some("127.0.0.1:9100".to_owned()),
            ..UiSettings::default()
        };
        assert_eq!(
            preview_env(&settings, tmp.path(), None),
            vec![(ADDR_ENV, "127.0.0.1:9100".to_owned())]
        );
    }

    /// A preview over `binary` for an app in `app_dir`, with no UI crate,
    /// built with no features.
    fn preview_over(mode: UiMode, binary: PathBuf, app_dir: &Path) -> UiPreview {
        UiPreview {
            mode,
            package: "shop-ui".to_owned(),
            dir: None,
            binary,
            app_dir: app_dir.to_path_buf(),
            reload_state: None,
            child: None,
            built_features: Some(Vec::new()),
        }
    }

    /// A script that stays up until it is killed.
    #[cfg(unix)]
    fn long_running_script(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("preview.sh");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make script executable");
        script
    }

    fn reload_state_in(dir: &Path) -> DevReloadState {
        DevReloadState {
            path: dir.join("reload.json"),
            version: 0,
            active_build_error: None,
            ui_build_error: None,
        }
    }

    #[test]
    fn off_resolves_no_preview_and_starts_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(resolve(UiMode::Off, None, tmp.path(), None).is_none());
        assert!(start(None, None).is_none());
    }

    #[test]
    fn a_missing_binary_does_not_start() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut preview = preview_over(UiMode::Only, tmp.path().join("absent"), tmp.path());
        assert!(!preview.start());
        assert!(!preview.is_running());
        assert!(!preview.runs_app());
        assert!(preview.dir().is_none());
    }

    #[test]
    fn no_tailwind_input_writes_no_stylesheet() {
        let tmp = tempfile::TempDir::new().unwrap();
        let preview = preview_over(UiMode::Only, tmp.path().join("absent"), tmp.path());
        assert!(!preview.tailwind_build());
    }

    #[cfg(unix)]
    #[test]
    fn the_preview_starts_restarts_and_stops() {
        let tmp = tempfile::TempDir::new().unwrap();
        let script = long_running_script(tmp.path());
        let mut preview = preview_over(UiMode::Alongside, script, tmp.path());
        assert!(preview.runs_app());
        assert!(preview.start());
        let first = preview.child.as_ref().map(Child::id);
        preview.restart();
        assert!(preview.is_running());
        assert_ne!(
            preview.child.as_ref().map(Child::id),
            first,
            "a new process"
        );
        preview.stop();
        assert!(!preview.is_running());
        preview.stop();
    }

    #[cfg(unix)]
    #[test]
    fn a_config_change_restarts_the_preview_and_reloads_the_page() {
        let tmp = tempfile::TempDir::new().unwrap();
        let script = long_running_script(tmp.path());
        let mut preview = preview_over(UiMode::Only, script, tmp.path());
        assert!(preview.start());
        let first = preview.child.as_ref().map(Child::id);
        let mut state = reload_state_in(tmp.path());
        let plan = ChangePlan {
            restart: true,
            reload: ReloadKind::Full,
            ..ChangePlan::default()
        };
        execute_only(plan, &mut preview, Some(&mut state));
        assert_ne!(preview.child.as_ref().map(Child::id), first);
        assert_eq!(
            std::fs::read_to_string(&state.path).unwrap(),
            r#"{"kind":"full","version":1}"#
        );
    }

    #[test]
    fn a_static_save_reloads_the_page_with_no_restart() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut preview = preview_over(UiMode::Only, tmp.path().join("absent"), tmp.path());
        let mut state = reload_state_in(tmp.path());
        let plan = ChangePlan {
            reload: ReloadKind::Full,
            ..ChangePlan::default()
        };
        execute_only(plan, &mut preview, Some(&mut state));
        assert!(!preview.is_running());
        assert_eq!(state.version, 1);

        // A CSS change with no Tailwind input applies nothing.
        let css = ChangePlan {
            tailwind: true,
            reload: ReloadKind::Css,
            ..ChangePlan::default()
        };
        execute_only(css, &mut preview, Some(&mut state));
        assert_eq!(state.version, 1, "nothing to reload");
        execute_only(ChangePlan::default(), &mut preview, None);
    }

    #[cfg(unix)]
    #[test]
    fn alongside_a_config_change_restarts_only_the_preview() {
        let tmp = tempfile::TempDir::new().unwrap();
        let script = long_running_script(tmp.path());
        let mut preview = preview_over(UiMode::Alongside, script, tmp.path());
        let plan = ChangePlan {
            restart: true,
            reload: ReloadKind::Full,
            ..ChangePlan::default()
        };
        assert!(execute_alongside(plan, &mut preview).is_none());
        assert!(preview.is_running());
        assert!(execute_alongside(ChangePlan::default(), &mut preview).is_none());
    }

    #[test]
    fn alongside_a_green_ui_build_clears_only_the_ui_errors() {
        let error = |message: &str| BuildDiagnostic {
            code: None,
            message: message.to_owned(),
            file: String::new(),
            line: 0,
            column: 0,
            rendered: String::new(),
        };
        let tmp = tempfile::TempDir::new().unwrap();
        let mut state = reload_state_in(tmp.path());
        let messages = |state: &DevReloadState| -> Vec<String> {
            let text = std::fs::read_to_string(&state.path).unwrap();
            let json: serde_json::Value = serde_json::from_str(&text).unwrap();
            json["build_error"]["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| d["message"].as_str().unwrap().to_owned())
                .collect()
        };

        state.signal_build_error(&[error("app")], true).unwrap();
        report_alongside(Err(vec![error("ui")]), true, &mut state);
        assert_eq!(messages(&state), ["app", "ui"]);

        // A config save restarts the app, then the preview builds.
        state.signal(ReloadKind::Full).unwrap();
        report_alongside(Ok(()), true, &mut state);
        assert_eq!(messages(&state), ["app"], "the app is still broken");

        report_alongside(Err(vec![error("ui")]), true, &mut state);
        state.signal_build_success(ReloadKind::Full).unwrap();
        assert_eq!(messages(&state), ["ui"], "the UI crate is still broken");

        report_alongside(Ok(()), true, &mut state);
        assert!(messages(&state).is_empty());
        let version = state.version;
        report_alongside(Ok(()), true, &mut state);
        assert_eq!(state.version, version, "no second reload");
    }
}
