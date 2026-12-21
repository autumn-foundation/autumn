//! `autumn generate model` — emit a `#[model]` struct, its migration, and a
//! `schema.rs` table block.

mod attrs;
mod cargo_deps;
mod existing;
mod fields;
mod metadata;
mod names;
mod options;
mod plan;
mod render;

pub(super) use self::cargo_deps::{
    MODEL_DEPS, TEMPLATE_SHIPPED_CARGO_DEPS, decimal_dep_features, model_deps, plan_cargo_deps,
    warn_if_existing_dep_below_version, warn_if_existing_dep_missing_features,
};
pub use self::cargo_deps::{ensure_cargo_dependencies, remove_cargo_dependencies};
pub(super) use self::existing::{
    augment_fields_for_soft_delete, check_reference_targets, model_file_exists,
    model_string_columns,
};
pub use self::fields::{
    LOCK_VERSION_COLUMN, apply_unique_flags, field_by_name, is_lock_version_column,
    lock_version_field, validate_lock_version_field,
};
pub use self::metadata::parse_model_metadata_for;
pub(super) use self::names::{validate_resource_name, validate_table_inference};
pub use self::options::ModelOptions;
pub use self::plan::{plan_model_with_options, plan_model_with_options_for_revert};

#[cfg(any(test, doc))]
pub use self::plan::plan_model;
#[cfg(test)]
pub(super) use self::render::render_model_file_for_test;

#[cfg(test)]
// Test inputs like `"email:String{encrypted:deterministic}"` are DSL tokens, not format
// strings.
#[allow(clippy::literal_string_with_formatting_args)]
mod tests;
