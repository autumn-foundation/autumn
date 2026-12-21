mod decimal_default;
mod encrypted;
mod enum_fields;
mod enum_state_machine;
mod id_type;
mod lock_version;
mod plan;
mod references;
mod soft_delete_sharding;
mod sqlite;
mod translatable;

use super::super::GenerateError;
use super::super::dsl::{IdType, parse_fields};
use super::super::emit::Plan;
use autumn_web::config::DatabaseBackend;

use super::cargo_deps::{
    MODEL_DEPS, dep_subtable_crate_name, ensure_cargo_dependencies, existing_dep_version_below,
    remove_cargo_dependencies, warn_if_existing_dep_below_version,
};
use super::existing::type_is_uuid;
use super::fields::apply_unique_flags;
use super::metadata::{parse_model_metadata, parse_model_metadata_for};
use super::names::{validate_resource_name, validate_table_inference};
use super::options::ModelOptions;
use super::plan::{plan_model, plan_model_with_options, plan_model_with_options_for_revert};
use super::render::render_model_file_for_test;

use crate::generate::Flags;
use crate::generate::emit::Action;
use std::fs;
use tempfile::TempDir;

fn project() -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
    tmp
}

/// A project whose `Cargo.toml` actually declares `autumn-web`, so the
/// feature-wiring pass has a dependency line to edit (the bare `project()`
/// fixture has none, which no real `autumn new` project ever does).
fn project_with_autumn_web_dep() -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = { version = \"0.6\" }\n",
    )
    .unwrap();
    tmp
}

fn paths(plan: &Plan) -> Vec<String> {
    plan.actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(&plan.project_root)
                .unwrap()
                .display()
                .to_string()
                // Normalize for cross-platform comparisons (Windows uses `\`).
                .replace('\\', "/")
        })
        .collect()
}
