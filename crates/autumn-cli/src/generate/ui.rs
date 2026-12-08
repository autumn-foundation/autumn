//! `autumn generate ui <name>`: add a component to the app's UI crate.
//!
//! The UI crate is the one `autumn new --ui` writes. Its
//! `src/components/mod.rs` holds two marker comments. This generator writes
//! `src/components/<name>.rs` and adds its module and its `register` call
//! above the markers.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::emit::{Plan, Revert};
use super::model::validate_resource_name;
use super::naming::{humanize_label, pascal, snake};
use super::{GenerateError, ensure_project_root};

/// The marker above which a component's `pub mod` line goes.
pub const MODULES_MARKER: &str = "// autumn:ui-modules";
/// The marker above which a component's `register` call goes.
pub const REGISTER_MARKER: &str = "// autumn:ui-register";

/// The path of the components module, from the UI crate root.
const COMPONENTS_MOD: &str = "src/components/mod.rs";

/// Names that collide with an item every component module already has.
const RESERVED: &[&str] = &["register", "tests", "mod"];

/// Compute the file actions for `autumn generate ui <name>`.
///
/// # Errors
/// The project root, the component name, or the UI crate is not valid, or
/// there is more than one UI crate.
pub fn plan_ui(project_root: &Path, name: &str) -> Result<Plan, GenerateError> {
    ensure_project_root(project_root)?;
    validate_resource_name(name)?;
    let snake_name = snake(name);
    if RESERVED.contains(&snake_name.as_str()) {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "each component module already has an item with this name".into(),
        ));
    }
    let ui_root = find_ui_crate(project_root)?;
    let mod_path = ui_root.join(COMPONENTS_MOD);
    let existing = std::fs::read_to_string(&mod_path)?;

    let mut plan = Plan::new(project_root);
    plan.create(
        ui_root
            .join("src/components")
            .join(format!("{snake_name}.rs")),
        render_component(&snake_name, &pascal(name)),
    );
    let updated = add_registration(&existing, &snake_name);
    if updated != existing {
        plan.modify(mod_path.clone(), updated);
    }
    plan.push_revert(Revert::ModDecl {
        path: mod_path.clone(),
        name: snake_name.clone(),
    });
    plan.push_revert(Revert::UiRegistration {
        path: mod_path,
        snake: snake_name,
    });
    Ok(plan)
}

/// The UI crate: `project_root` itself, or the one child directory with a
/// marked `src/components/mod.rs`.
fn find_ui_crate(project_root: &Path) -> Result<PathBuf, GenerateError> {
    if is_ui_crate(project_root) {
        return Ok(project_root.to_path_buf());
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(project_root)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && is_ui_crate(path))
        .collect();
    found.sort();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(GenerateError::Config(format!(
            "no UI crate found: `autumn generate ui` needs a directory with {COMPONENTS_MOD} \
             that holds the `{MODULES_MARKER}` and `{REGISTER_MARKER}` lines. \
             `autumn new <name> --ui` writes one. Run this command in the app or in the UI crate"
        ))),
        _ => Err(GenerateError::Config(format!(
            "more than one UI crate found ({}). Run this command in the UI crate to choose one",
            found
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn is_ui_crate(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(COMPONENTS_MOD))
        .is_ok_and(|text| text.contains(MODULES_MARKER) && text.contains(REGISTER_MARKER))
}

/// The registration line of a component.
fn register_line(snake_name: &str) -> String {
    format!("let catalogue = {snake_name}::register(catalogue);")
}

/// Add `pub mod <name>;` and its `register` call above the markers. A line
/// that is there already is not added again.
#[must_use]
pub fn add_registration(existing: &str, snake_name: &str) -> String {
    let module = format!("pub mod {snake_name};");
    let register = register_line(snake_name);
    let has = |line: &str| existing.lines().any(|l| l.trim() == line);
    let (has_module, has_register) = (has(&module), has(&register));
    let mut out = String::with_capacity(existing.len() + 96);
    for line in existing.split_inclusive('\n') {
        let indent = &line[..line.len() - line.trim_start().len()];
        let trimmed = line.trim();
        if trimmed == MODULES_MARKER && !has_module {
            let _ = writeln!(out, "{indent}{module}");
        }
        if trimmed == REGISTER_MARKER && !has_register {
            let _ = writeln!(out, "{indent}{register}");
        }
        out.push_str(line);
    }
    out
}

/// Remove the `register` call [`add_registration`] added.
#[must_use]
pub fn remove_registration(existing: &str, snake_name: &str) -> String {
    let register = register_line(snake_name);
    existing
        .split_inclusive('\n')
        .filter(|line| line.trim() != register)
        .collect()
}

fn render_component(snake_name: &str, pascal_name: &str) -> String {
    let title = humanize_label(snake_name);
    let id = snake_name.replace('_', "-");
    format!(
        r#"//! The {title} component.

use autumn_ui::AssetUrls;
use autumn_ui::fixture::{{Catalogue, Fixture}};
use maud::{{Markup, html}};

/// What the {title} component shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct {pascal_name}View {{
    /// The heading.
    pub title: String,
}}

impl {pascal_name}View {{
    /// A view with sample data, for fixtures.
    #[must_use]
    pub fn sample() -> Self {{
        Self {{
            title: "{title}".to_owned(),
        }}
    }}
}}

/// The markup. A handler builds the view from its data and calls this.
#[must_use]
pub fn {snake_name}(view: &{pascal_name}View) -> Markup {{
    html! {{
        section class="rounded border p-4" {{
            h2 {{ (view.title) }}
        }}
    }}
}}

fn sample(_: &dyn AssetUrls) -> Markup {{
    {snake_name}(&{pascal_name}View::sample())
}}

/// Add one fixture for each state of the component.
#[must_use]
pub fn register(catalogue: Catalogue) -> Catalogue {{
    catalogue.fixture(Fixture::fragment("{id}", "{title}", sample).group("Components"))
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::Flags;
    use std::fs;
    use tempfile::TempDir;

    const MOD_RS: &str = "use autumn_ui::fixture::Catalogue;\n\
        \n\
        pub mod greeting;\n\
        // autumn:ui-modules\n\
        \n\
        #[must_use]\n\
        pub fn register(catalogue: Catalogue) -> Catalogue {\n    \
        let catalogue = greeting::register(catalogue);\n    \
        // autumn:ui-register\n    \
        catalogue\n\
        }\n";

    /// An app at the root, with its UI crate in `shop-ui`.
    fn app() -> TempDir {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"shop\"\n").unwrap();
        ui_crate(&tmp.path().join("shop-ui"));
        tmp
    }

    fn ui_crate(dir: &Path) {
        fs::create_dir_all(dir.join("src/components")).unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]\nname=\"shop-ui\"\n").unwrap();
        fs::write(dir.join(COMPONENTS_MOD), MOD_RS).unwrap();
    }

    #[test]
    fn writes_the_component_and_registers_it() {
        let tmp = app();
        plan_ui(tmp.path(), "price_tag")
            .unwrap()
            .execute(Flags::default())
            .unwrap();

        let ui = tmp.path().join("shop-ui");
        let component = fs::read_to_string(ui.join("src/components/price_tag.rs")).unwrap();
        assert!(component.contains("pub struct PriceTagView"), "{component}");
        assert!(
            component.contains("pub fn price_tag(view: &PriceTagView) -> Markup"),
            "{component}"
        );
        assert!(
            component.contains(r#"Fixture::fragment("price-tag", "Price Tag", sample)"#),
            "{component}"
        );

        let module = fs::read_to_string(ui.join(COMPONENTS_MOD)).unwrap();
        assert!(
            module.contains("pub mod greeting;\npub mod price_tag;\n// autumn:ui-modules\n"),
            "{module}"
        );
        assert!(
            module.contains(
                "    let catalogue = price_tag::register(catalogue);\n    // autumn:ui-register\n"
            ),
            "{module}"
        );
    }

    #[test]
    fn a_pascal_name_gives_a_snake_module() {
        let tmp = app();
        let plan = plan_ui(tmp.path(), "PriceTag").unwrap();
        plan.execute(Flags::default()).unwrap();
        assert!(
            tmp.path()
                .join("shop-ui/src/components/price_tag.rs")
                .is_file()
        );
    }

    #[test]
    fn runs_in_the_ui_crate_too() {
        let tmp = app();
        let ui = tmp.path().join("shop-ui");
        plan_ui(&ui, "badge")
            .unwrap()
            .execute(Flags::default())
            .unwrap();
        assert!(ui.join("src/components/badge.rs").is_file());
    }

    #[test]
    fn no_ui_crate_is_an_error_that_names_autumn_new_ui() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        let Err(GenerateError::Config(message)) = plan_ui(tmp.path(), "badge") else {
            panic!("expected a config error");
        };
        assert!(message.contains("autumn new <name> --ui"), "{message}");
    }

    #[test]
    fn a_components_module_without_markers_is_not_a_ui_crate() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        fs::create_dir_all(tmp.path().join("x-ui/src/components")).unwrap();
        fs::write(tmp.path().join("x-ui").join(COMPONENTS_MOD), "pub mod a;\n").unwrap();
        assert!(matches!(
            plan_ui(tmp.path(), "badge"),
            Err(GenerateError::Config(_))
        ));
    }

    #[test]
    fn two_ui_crates_is_an_error_that_names_both() {
        let tmp = app();
        ui_crate(&tmp.path().join("admin-ui"));
        let Err(GenerateError::Config(message)) = plan_ui(tmp.path(), "badge") else {
            panic!("expected a config error");
        };
        assert!(
            message.contains("admin-ui") && message.contains("shop-ui"),
            "{message}"
        );
    }

    #[test]
    fn reserved_and_keyword_names_are_refused() {
        let tmp = app();
        for name in ["register", "tests", "match", "9lives", "price-tag"] {
            assert!(
                matches!(
                    plan_ui(tmp.path(), name),
                    Err(GenerateError::InvalidName(..))
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn an_existing_component_is_a_collision() {
        let tmp = app();
        fs::write(
            tmp.path().join("shop-ui/src/components/greeting.rs"),
            "// mine\n",
        )
        .unwrap();
        let result = plan_ui(tmp.path(), "greeting")
            .unwrap()
            .execute(Flags::default());
        assert!(
            matches!(result, Err(GenerateError::Collisions(_))),
            "{result:?}"
        );
    }

    #[test]
    fn a_forced_rerun_does_not_register_twice() {
        let tmp = app();
        let force = Flags {
            dry_run: false,
            force: true,
        };
        plan_ui(tmp.path(), "badge")
            .unwrap()
            .execute(Flags::default())
            .unwrap();
        plan_ui(tmp.path(), "badge")
            .unwrap()
            .execute(force)
            .unwrap();
        let module = fs::read_to_string(tmp.path().join("shop-ui").join(COMPONENTS_MOD)).unwrap();
        assert_eq!(module.matches("pub mod badge;").count(), 1, "{module}");
        assert_eq!(
            module.matches("badge::register(catalogue)").count(),
            1,
            "{module}"
        );
    }

    #[test]
    fn destroy_removes_the_file_and_both_lines() {
        let tmp = app();
        plan_ui(tmp.path(), "badge")
            .unwrap()
            .execute(Flags::default())
            .unwrap();
        plan_ui(tmp.path(), "badge")
            .unwrap()
            .revert(Flags::default())
            .unwrap();
        let ui = tmp.path().join("shop-ui");
        assert!(!ui.join("src/components/badge.rs").exists());
        assert_eq!(fs::read_to_string(ui.join(COMPONENTS_MOD)).unwrap(), MOD_RS);
    }

    #[test]
    fn remove_registration_leaves_other_lines() {
        let with = add_registration(MOD_RS, "badge");
        assert_eq!(
            remove_registration(&with, "badge")
                .matches("register(")
                .count(),
            2
        );
        assert_eq!(remove_registration(MOD_RS, "badge"), MOD_RS);
    }
}
