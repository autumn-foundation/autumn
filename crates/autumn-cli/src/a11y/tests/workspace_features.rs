//! Workspace features.

use super::*;

// ── Workspace features (issue #3458) ───────────────────────────────────

/// The `views` crate: a handler with one call gated on `feature`.
fn views_src(feature: &str) -> String {
    format!(
        r#"
            #[get("/a")]
            async fn a() -> Markup {{
                #[cfg(feature = "{feature}")]
                let _y = gated();
                html! {{ span {{ "a" }} }}
            }}

            fn gated() -> Markup {{ html! {{ img src="/y.png"; }} }}
            "#
    )
}

/// A workspace in a temp dir with `views/src/lib.rs` from [`views_src`]
/// and an empty `app/src/lib.rs`. `files` are `(path, text)` pairs.
fn workspace(feature: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/src")).unwrap();
    std::fs::create_dir_all(root.join("views/src")).unwrap();
    std::fs::write(root.join("app/src/lib.rs"), "").unwrap();
    std::fs::write(root.join("views/src/lib.rs"), views_src(feature)).unwrap();
    for (path, text) in files {
        std::fs::write(root.join(path), text).unwrap();
    }
    dir
}

const WS_ROOT: &str = "[workspace]\nmembers = [\"app\", \"views\"]\nresolver = \"2\"\n";
const VIEWS_EXTRA: &str = "[package]\nname = \"views\"\nversion = \"0.1.0\"\n\n\
        [features]\nextra = []\n";

/// The `app` manifest, with `rest` after its `[package]` table.
fn app_manifest(rest: &str) -> String {
    format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n{rest}")
}

/// Whether the call that `views` gates is kept, for `selection`.
fn views_gate_on(dir: &tempfile::TempDir, selection: &CargoFeatures) -> bool {
    !routes_in(dir.path(), selection).is_empty()
}

#[test]
fn a_feature_reaches_only_the_crates_that_declare_it() {
    // As Cargo does: `--features admin` turns `admin` on in `app` only.
    let app = app_manifest("[features]\nadmin = []\n");
    let dir = workspace(
        "admin",
        &[
            ("Cargo.toml", WS_ROOT),
            ("app/Cargo.toml", &app),
            ("views/Cargo.toml", VIEWS_EXTRA),
        ],
    );
    assert!(!views_gate_on(&dir, &with_features(&["admin"])));
    // A crate that declares the name gets it.
    assert!(extra_on("", &with_features(&["extra"])));
    // A name for one package reaches that package only.
    assert!(extra_on("", &with_features(&["views/extra"])));
    assert!(!extra_on(
        "[features]\nextra = []\n",
        &with_features(&["app/extra"])
    ));
}

/// [`views_gate_on`] for `extra`, with `app` built from `rest`.
fn extra_on(rest: &str, selection: &CargoFeatures) -> bool {
    let app = app_manifest(rest);
    let dir = workspace(
        "extra",
        &[
            ("Cargo.toml", WS_ROOT),
            ("app/Cargo.toml", &app),
            ("views/Cargo.toml", VIEWS_EXTRA),
        ],
    );
    views_gate_on(&dir, selection)
}

#[test]
fn a_feature_that_a_dependent_turns_on_is_on() {
    let none = CargoFeatures::default();
    assert!(!extra_on("", &none));
    assert!(extra_on(
        "[dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n",
        &none
    ));
    // A renamed dependency.
    assert!(extra_on(
        "[dependencies]\nv = { package = \"views\", path = \"../views\", features = [\"extra\"] }\n",
        &none
    ));
    // A target table counts when its `cfg` holds on the host.
    assert!(extra_on(
        "[target.'cfg(all())'.dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n",
        &none
    ));
    assert!(!extra_on(
        "[target.'cfg(any())'.dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n",
        &none
    ));
    let triple = format!(
        "[target.{}.dependencies]\nviews = {{ path = \"../views\", features = [\"extra\"] }}\n",
        env!("AUTUMN_HOST_TARGET")
    );
    assert!(extra_on(&triple, &none));

    // A dev or build dependency is not in the build of `views`.
    assert!(!extra_on(
        "[dev-dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n",
        &none
    ));
    assert!(!extra_on(
        "[build-dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n",
        &none
    ));
}

#[test]
fn a_dependency_feature_entry_turns_the_feature_on() {
    let deps = "[dependencies]\nviews = { path = \"../views\" }\n";
    let rest = format!("[features]\nadmin = [\"views/extra\"]\n\n{deps}");
    assert!(!extra_on(&rest, &CargoFeatures::default()));
    assert!(extra_on(&rest, &with_features(&["admin"])));
    let weak = format!("[features]\nadmin = [\"views?/extra\"]\n\n{deps}");
    assert!(extra_on(&weak, &with_features(&["admin"])));
    let default = format!("[features]\ndefault = [\"views/extra\"]\n\n{deps}");
    assert!(extra_on(&default, &CargoFeatures::default()));
}

#[test]
fn an_optional_dependency_passes_features_only_when_it_is_on() {
    let deps = "[dependencies]\nviews = { path = \"../views\", optional = true, features = [\"extra\"] }\n";
    let rest = format!("[features]\nui = [\"dep:views\"]\nweak = [\"views?/extra\"]\n\n{deps}");
    assert!(!extra_on(&rest, &CargoFeatures::default()));
    // A weak entry does not turn the dependency on.
    assert!(!extra_on(&rest, &with_features(&["weak"])));
    assert!(extra_on(&rest, &with_features(&["ui"])));
    // The implicit feature of the dependency turns it on.
    assert!(extra_on(deps, &with_features(&["views"])));
    let strong = "[features]\nadmin = [\"views/extra\"]\n\n\
            [dependencies]\nviews = { path = \"../views\", optional = true }\n";
    assert!(extra_on(strong, &with_features(&["admin"])));
}

#[test]
fn a_dependent_turns_on_the_default_features() {
    let views = "[package]\nname = \"views\"\nversion = \"0.1.0\"\n\n\
            [features]\ndefault = [\"extra\"]\nextra = []\n";
    let check = |deps: &str| {
        let app = app_manifest(deps);
        let dir = workspace(
            "extra",
            &[
                ("Cargo.toml", WS_ROOT),
                ("app/Cargo.toml", &app),
                ("views/Cargo.toml", views),
            ],
        );
        let selection = CargoFeatures {
            no_default: true,
            ..CargoFeatures::default()
        };
        views_gate_on(&dir, &selection)
    };
    assert!(check("[dependencies]\nviews = { path = \"../views\" }\n"));
    assert!(!check(
        "[dependencies]\nviews = { path = \"../views\", default-features = false }\n"
    ));
    assert!(!check(""));
}

#[test]
fn a_workspace_dependency_passes_its_features() {
    let root = "[workspace]\nmembers = [\"app\", \"views\"]\n\n\
            [workspace.dependencies]\nviews = { path = \"views\", features = [\"extra\"] }\n";
    let app = app_manifest("[dependencies]\nviews = { workspace = true }\n");
    let dir = workspace(
        "extra",
        &[
            ("Cargo.toml", root),
            ("app/Cargo.toml", &app),
            ("views/Cargo.toml", VIEWS_EXTRA),
        ],
    );
    assert!(views_gate_on(&dir, &CargoFeatures::default()));
}

#[test]
fn a_dependent_outside_the_scan_root_turns_on_nothing() {
    let app =
        app_manifest("[dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n");
    let dir = workspace(
        "extra",
        &[
            ("Cargo.toml", WS_ROOT),
            ("app/Cargo.toml", &app),
            ("views/Cargo.toml", VIEWS_EXTRA),
        ],
    );
    assert!(views_gate_on(&dir, &CargoFeatures::default()));
    let views = dir.path().join("views");
    assert!(routes_in(&views, &CargoFeatures::default()).is_empty());
}

#[test]
fn a_member_cannot_turn_off_workspace_default_features() {
    let views = "[package]\nname = \"views\"\nversion = \"0.1.0\"\n\n\
            [features]\ndefault = [\"extra\"]\nextra = []\n";
    let check = |ws_entry: &str, member: &str| {
        let root = format!(
            "[workspace]\nmembers = [\"app\", \"views\"]\n\n\
                 [workspace.dependencies]\nviews = {ws_entry}\n"
        );
        let app = app_manifest(&format!("[dependencies]\nviews = {member}\n"));
        let dir = workspace(
            "extra",
            &[
                ("Cargo.toml", &root),
                ("app/Cargo.toml", &app),
                ("views/Cargo.toml", views),
            ],
        );
        let selection = CargoFeatures {
            no_default: true,
            ..CargoFeatures::default()
        };
        views_gate_on(&dir, &selection)
    };
    let on = "{ path = \"views\" }";
    let off = "{ path = \"views\", default-features = false }";
    assert!(check(on, "{ workspace = true, default-features = false }"));
    assert!(!check(off, "{ workspace = true }"));
    assert!(check(off, "{ workspace = true, default-features = true }"));
}

#[test]
fn host_cfg_reads_a_target_key_for_this_host() {
    let unix = Some(cfg!(unix));
    assert_eq!(host_cfg("cfg(unix)"), unix);
    assert_eq!(host_cfg("cfg(not(unix))"), unix.map(|on| !on));
    assert_eq!(host_cfg("cfg(windows)"), Some(cfg!(windows)));
    let os = format!("cfg(target_os = \"{}\")", std::env::consts::OS);
    assert_eq!(host_cfg(&os), Some(true));
    let arch = format!("cfg(target_arch = \"{}\")", std::env::consts::ARCH);
    assert_eq!(host_cfg(&arch), Some(true));
    assert_eq!(host_cfg("cfg(target_os = \"plan9\")"), Some(false));
    assert_eq!(host_cfg("cfg(all(unix, windows))"), Some(false));
    assert_eq!(
        host_cfg("cfg(any(unix, windows, target_os = \"wasi\"))"),
        Some(true)
    );
    // A target triple, and `target_env`, read the build target.
    assert_eq!(host_cfg(env!("AUTUMN_HOST_TARGET")), Some(true));
    assert_eq!(host_cfg("riscv64gc-unknown-plan9"), Some(false));
    let target_env = format!("cfg(target_env = \"{}\")", env!("AUTUMN_TARGET_ENV"));
    assert_eq!(host_cfg(&target_env), Some(true));
    // The scan cannot decide this one.
    assert_eq!(host_cfg("cfg(panic = \"unwind\")"), None);
    assert_eq!(host_cfg("cfg(all(panic = \"unwind\", any()))"), Some(false));
}

#[test]
fn a_root_patch_with_a_path_names_a_crate_of_the_scan() {
    let check = |root: &str| {
        let app =
            app_manifest("[dependencies]\nviews = { version = \"0.1\", features = [\"extra\"] }\n");
        let dir = workspace(
            "extra",
            &[
                ("Cargo.toml", root),
                ("app/Cargo.toml", &app),
                ("views/Cargo.toml", VIEWS_EXTRA),
            ],
        );
        views_gate_on(&dir, &CargoFeatures::default())
    };
    assert!(check(&format!(
        "{WS_ROOT}\n[patch.crates-io]\nviews = {{ path = \"views\" }}\n"
    )));
    assert!(!check(WS_ROOT));
}

#[test]
fn an_optional_dependency_of_another_host_is_still_a_feature() {
    // Cargo turns on `feature = "extra"` on any host, but does not build
    // the dependency.
    let views = "[package]\nname = \"views\"\nversion = \"0.1.0\"\n\n\
            [target.'cfg(any())'.dependencies]\nextra = { path = \"../extra\", optional = true }\n";
    let dir = workspace(
        "extra",
        &[
            ("Cargo.toml", WS_ROOT),
            ("app/Cargo.toml", &app_manifest("")),
            ("views/Cargo.toml", views),
        ],
    );
    assert!(views_gate_on(&dir, &with_features(&["extra"])));
    let all = CargoFeatures {
        all: true,
        ..CargoFeatures::default()
    };
    assert!(views_gate_on(&dir, &all));
    assert!(!views_gate_on(&dir, &CargoFeatures::default()));
}

#[test]
fn a_crate_outside_the_workspace_passes_no_features() {
    // `fuzz` is its own workspace, as in this repository.
    let root =
        "[workspace]\nmembers = [\"app\", \"views\"]\nexclude = [\"fuzz\"]\nresolver = \"2\"\n";
    let fuzz = "[package]\nname = \"fuzz\"\nversion = \"0.1.0\"\n\n\
            [workspace]\n\n\
            [dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n";
    let app = app_manifest("");
    let dir = workspace(
        "extra",
        &[
            ("Cargo.toml", root),
            ("app/Cargo.toml", &app),
            ("views/Cargo.toml", VIEWS_EXTRA),
        ],
    );
    std::fs::create_dir_all(dir.path().join("fuzz/src")).unwrap();
    std::fs::write(dir.path().join("fuzz/src/lib.rs"), "").unwrap();
    std::fs::write(dir.path().join("fuzz/Cargo.toml"), fuzz).unwrap();
    assert!(!views_gate_on(&dir, &CargoFeatures::default()));
}

#[test]
fn resolver_1_passes_dev_dependency_features() {
    let check = |resolver: &str| {
        let root = format!("[workspace]\nmembers = [\"app\", \"views\"]\n{resolver}");
        let app = app_manifest(
            "[dev-dependencies]\nviews = { path = \"../views\", features = [\"extra\"] }\n",
        );
        let dir = workspace(
            "extra",
            &[
                ("Cargo.toml", &root),
                ("app/Cargo.toml", &app),
                ("views/Cargo.toml", VIEWS_EXTRA),
            ],
        );
        views_gate_on(&dir, &CargoFeatures::default())
    };
    // A virtual workspace with no `resolver` uses resolver 1.
    assert!(check(""));
    assert!(check("resolver = \"1\"\n"));
    assert!(!check("resolver = \"2\"\n"));
}

#[test]
fn an_optional_build_dependency_is_a_declared_feature() {
    let table: toml::Table = toml::from_str(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [build-dependencies]\nbd = { version = \"1\", optional = true }\n",
    )
    .unwrap();
    assert!(declared_features(&table).contains("bd"));
}

#[test]
fn features_pass_along_a_chain_of_dependents() {
    // `app` turns on `mid/more`, and `more` turns on `views/extra`.
    let root = "[workspace]\nmembers = [\"app\", \"mid\", \"views\"]\n";
    let app = app_manifest("[dependencies]\nmid = { path = \"../mid\", features = [\"more\"] }\n");
    let mid = "[package]\nname = \"mid\"\nversion = \"0.1.0\"\n\n\
            [features]\nmore = [\"views/extra\"]\n\n\
            [dependencies]\nviews = { path = \"../views\" }\n";
    let dir = workspace(
        "extra",
        &[
            ("Cargo.toml", root),
            ("app/Cargo.toml", &app),
            ("views/Cargo.toml", VIEWS_EXTRA),
        ],
    );
    std::fs::create_dir_all(dir.path().join("mid/src")).unwrap();
    std::fs::write(dir.path().join("mid/src/lib.rs"), "").unwrap();
    std::fs::write(dir.path().join("mid/Cargo.toml"), mid).unwrap();
    assert!(views_gate_on(&dir, &CargoFeatures::default()));
}
