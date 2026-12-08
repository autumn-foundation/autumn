//! `autumn generate scaffold` — full CRUD scaffold.
//!
//! Builds on top of [`model::plan_model`](crate::generate::model::plan_model) and adds:
//!
//! - A `#[repository(Model, api = "/api/<plural>")]` block for JSON reads/writes.
//! - HTML route handlers for `index`, `show`, `new_form`, `create`, `edit_form`,
//!   and `update`, returning Maud `Markup`.
//! - A `tests/<snake>.rs` smoke test that asserts the index route returns 200.
//! - Updates to `src/main.rs` registering all new routes in `routes![ … ]`.

use std::path::Path;

use crate::generate::GenerateError;
use crate::generate::emit::Plan;
use crate::generate::model::ModelOptions;

mod changeset;
mod columns;
mod csv;
mod form;
mod layout;
mod main_rs;
mod plan;
mod repository;
mod routes;
mod smoke;
mod smoke_data;
mod smoke_paths;
mod views;

pub use self::layout::has_shared_layout;
pub(super) use self::main_rs::remove_submit_token_exempt_from_toml;
use self::plan::plan_scaffold_with_options_impl;
pub(super) use self::repository::render_repository_for_pull;

/// Extra dependencies the *scaffold* generator's output requires on top of
/// [`crate::generate::model::MODEL_DEPS`] — `maud` for HTML rendering and URL-encoded
/// form helpers for blank nullable-field normalization.
pub(super) const SCAFFOLD_EXTRA_DEPS: &[(&str, &str)] = &[
    ("maud", "{ version = \"0.27\", features = [\"axum\"] }"),
    ("serde_urlencoded", "\"0.7\""),
    ("url", "\"2\""),
];

/// Optional metadata applied by `autumn generate scaffold`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent scaffold flags, not a state machine
pub struct ScaffoldOptions {
    /// Model-level field metadata.
    pub model: ModelOptions,
    /// Repository derived-query specs in `method:field` form.
    pub queries: Vec<String>,
    /// Scaffold a JSON-only API resource.
    pub api: bool,
    /// Emit `broadcasts = true` on the repository, a `LiveFragment` impl,
    /// an SSE events route, and an SSE-wired list container in the index view.
    pub live: bool,
    /// Emit per-field inline validation endpoints and `hx-post` attributes on
    /// form inputs (requires `--live`).
    pub live_validation: bool,
    /// Opt out of generating a record-level authorization `Policy`/`Scope` for
    /// the resource (issue #1125). `false` (the default) generates the policy,
    /// registers it, and — when an owner column is detected on the standard
    /// (non-live, non-sharded) path — authorizes the mutating HTML handlers and
    /// scopes the index. `--api` scaffolds never generate a policy.
    pub no_policy: bool,
    /// Bind this resource to a parent as its child (issue #1323) —
    /// `--belongs-to Post`. Names the parent in `PascalCase` or `snake_case`;
    /// the foreign key is this scaffold's own `references` column targeting the
    /// parent's table (`post:references` -> `post_id`).
    ///
    /// `Some(parent)` adds a nested read route (`GET
    /// /<parents>/{<fk>}/<children>`), a nested create route whose FK comes from
    /// the path rather than the submitted body, a children list + inline create
    /// form injected into the parent's generated `show` view, and back-links in
    /// both directions. `None` (the default) keeps the flat, single-table
    /// scaffold's output byte-for-byte unchanged.
    pub belongs_to: Option<String>,
    /// Maintain a `{child}_count` column on the parent (issue #1325) —
    /// `--counter-cache`, which requires `--belongs-to`. Adds `counter_cache` to
    /// the generated child model's `#[belongs_to(...)]` and a migration adding
    /// `{child}_count BIGINT NOT NULL DEFAULT 0` to the parent's table.
    pub counter_cache: bool,
    /// Emit translatable views (issue #1349) — `--i18n`. Every user-facing
    /// string in the generated HTML views (page titles, headings, buttons,
    /// links, per-field labels) becomes a `t!(locale, "key")` lookup, each
    /// view-rendering handler takes the `Locale` extractor, and the keys are
    /// back-filled into `i18n/en.ftl` with their English values — so a
    /// default-locale app renders exactly as it does without the flag, and
    /// adding a locale is a `.ftl` file rather than a Rust edit.
    ///
    /// `false` (the default) keeps the scaffold's output byte-for-byte
    /// unchanged: [`crate::generate::scaffold_i18n::ViewLabels`] is an identity function
    /// over the literal expressions the plain path emits.
    pub i18n: bool,
    /// Emit the CSV import surface (issue #1393) — `--import`. Adds a
    /// `GET /{plural}/import` upload form and a `POST /{plural}/import`
    /// handler that parses the uploaded multipart CSV, previews it with
    /// `autumn_web::data::csv::import_csv` in `ImportMode::DryRun` unless the
    /// submit explicitly confirms a commit, and renders the per-row
    /// `ImportReport`. The confirmed commit writes through the repository's
    /// `save_many_skip_invalid`.
    ///
    /// The import decodes rows against the SAME `CsvSchema` impl the export
    /// (issue #1315) emits — one column map for both directions — so it is
    /// honoured exactly where that export is emitted, and warns (naming the
    /// reason) where it is not.
    ///
    /// `false` (the default) keeps the scaffold's output byte-for-byte
    /// unchanged.
    pub import: bool,
    /// The schema.org type the resource is — `--schema-org Recipe`. The show
    /// view renders a JSON-LD block of that type, built from the columns that
    /// match its properties (see [`crate::generate::schema_org::bind`]). With no fields
    /// given, the type's required and recommended properties become the
    /// fields. `None` (the default) keeps the output unchanged.
    pub schema_org: Option<String>,
    /// `--schema-org-map column=property` pairs that bind a column the names
    /// do not match. `offers.price` names a property of a nested node.
    pub schema_org_map: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QuerySpec {
    method: String,
    field_name: String,
    rust_type: String,
}

/// Compute the file actions for `autumn generate scaffold`.
///
/// # Errors
/// Surfaces any planning error from the underlying [`plan_model`] call as
/// well as project-layout problems (missing `src/main.rs`).
#[cfg(test)]
pub fn plan_scaffold(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
) -> Result<Plan, GenerateError> {
    plan_scaffold_with_options(
        project_root,
        name,
        field_tokens,
        timestamp,
        &ScaffoldOptions::default(),
    )
}

/// Compute the file actions for `autumn generate scaffold`, using optional
/// metadata flags.
///
/// # Errors
/// Surfaces any planning error from the underlying model generation as well
/// as project-layout, repository query, and metadata problems.
pub fn plan_scaffold_with_options(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
    options: &ScaffoldOptions,
) -> Result<Plan, GenerateError> {
    // Generate path, with the shared-layout preflight. Destroy goes through
    // `plan_scaffold_with_options_for_revert`, which skips it (#1834).
    plan_scaffold_with_options_impl(project_root, name, field_tokens, timestamp, options, false)
}

/// Compute the file actions for `autumn destroy scaffold …`.
///
/// Identical to [`plan_scaffold_with_options`] except it recomputes the plan for
/// the revert path: it skips the generate-only shared-layout preflight so
/// cleanup still succeeds in a project whose shared `pub fn layout` is missing or
/// renamed (e.g. one scaffolded by an older CLI, or one whose `layout` was since
/// renamed). `autumn destroy scaffold` reverts the returned plan; the preflight
/// would otherwise hard-fail the destroy before any generated file is removed,
/// stranding the files it is meant to remove (issue #1834).
///
/// # Errors
/// Same as [`plan_scaffold_with_options`], minus the shared-layout preflight.
pub fn plan_scaffold_with_options_for_revert(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
    options: &ScaffoldOptions,
) -> Result<Plan, GenerateError> {
    plan_scaffold_with_options_impl(project_root, name, field_tokens, timestamp, options, true)
}

#[cfg(test)]
// Test inputs like `"slug:slug{from:title}"` are DSL tokens, not format strings.
#[allow(clippy::literal_string_with_formatting_args)]
mod tests;
