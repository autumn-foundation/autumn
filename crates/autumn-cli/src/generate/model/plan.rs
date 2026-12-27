//! The `generate model` plan builders.

use super::super::dsl::{Field, IdType, parse_fields};
use super::super::emit::{Action, Plan, Revert};
use super::super::naming::{pascal, pluralize, snake};
use super::super::schema_edit::{
    add_mod_declaration, add_search_down_sql_for, add_search_up_sql_for,
    append_schema_table_with_id_for, create_table_sql_with_metadata_and_id_for, drop_table_sql,
    ensure_autumn_web_feature, link_models_into_seed_bin, position_triggers_down_sql_for,
    position_triggers_up_sql_for,
};
use super::super::{GenerateError, detect_backend, ensure_project_root, read_or_empty};
use autumn_web::config::DatabaseBackend;
use std::path::Path;

use super::cargo_deps::{
    decimal_dep_features, model_deps, plan_cargo_deps, warn_if_existing_dep_missing_features,
};
use super::existing::{augment_fields_for_soft_delete, check_reference_targets};
use super::fields::{
    LOCK_VERSION_COLUMN, apply_unique_flags, lock_version_field, validate_lock_version_field,
};
use super::metadata::{
    encryption_key_material_warning, parse_model_metadata_for, validate_encrypted_fields,
    validate_translatable_fields,
};
use super::names::{
    validate_enum_field_collisions, validate_field_names, validate_resource_name,
    validate_table_inference,
};
use super::options::ModelOptions;
use super::render::render_model_file;

/// Compute every action a `generate model` invocation would perform.
///
/// Planning-only step — no file is *written* here (that's [`Plan::execute`]).
/// It does read a few existing files (`mod.rs`/`schema.rs` to merge into, and
/// any `references` target's model file to validate it — see
/// [`check_reference_targets`]), so tests can inspect the emitted file list
/// and contents without any writes reaching disk.
///
/// # Errors
/// Surfaces project-layout, DSL, and naming errors before any file is written.
#[allow(dead_code)]
pub fn plan_model(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
) -> Result<Plan, GenerateError> {
    plan_model_with_options(
        project_root,
        name,
        field_tokens,
        timestamp,
        &ModelOptions::default(),
    )
}

/// Compute every action a `generate model` invocation would perform, using
/// optional metadata flags supplied by higher-level generators.
///
/// # Errors
/// Surfaces project-layout, DSL, naming, and metadata errors before any file is written.
pub fn plan_model_with_options(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
    options: &ModelOptions,
) -> Result<Plan, GenerateError> {
    plan_model_with_options_impl(project_root, name, field_tokens, timestamp, options, false)
}

/// [`plan_model_with_options`], but for `autumn destroy model` (and the
/// scaffold's own destroy path), which recomputes the plan it is about to
/// revert.
///
/// Skips the *generation-only* semantic checks: a model created before those
/// checks existed — a `lock_version:String` column, say, or a lock-only model —
/// must still be removable. Refusing during the recompute happens before
/// [`Plan::revert`] ever sees `--force`, so it would strand exactly the files
/// the user is asking to delete. Same posture as the scaffold's shared-layout
/// preflight (issue #1834) and the migration destroy fallback (issue #1048).
///
/// Structural errors (project layout, bad field syntax, name collisions) still
/// apply: without them there is no plan to revert at all.
///
/// # Errors
/// Surfaces project-layout, DSL, and naming errors before any file is touched.
pub fn plan_model_with_options_for_revert(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
    options: &ModelOptions,
) -> Result<Plan, GenerateError> {
    plan_model_with_options_impl(project_root, name, field_tokens, timestamp, options, true)
}

/// Shared implementation of [`plan_model_with_options`]. `for_revert` skips the
/// generation-only compatibility checks — see
/// [`plan_model_with_options_for_revert`].
#[allow(
    clippy::too_many_lines,
    reason = "linear sequence of independent file/revert steps mirroring the files this \
              generator emits; splitting it up would not make any single step clearer"
)]
pub(super) fn plan_model_with_options_impl(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
    options: &ModelOptions,
    for_revert: bool,
) -> Result<Plan, GenerateError> {
    ensure_project_root(project_root)?;
    validate_resource_name(name)?;
    // `destroy` recomputes the plan for a resource generated before this check
    // existed; it must still be able to remove it.
    if !for_revert {
        validate_table_inference(name)?;
    }
    let mut fields = parse_fields(field_tokens)?;
    apply_unique_flags(&mut fields, &options.uniques)?;
    validate_field_names(&fields)?;
    // Runs after `apply_unique_flags`: the `--unique`/`--default` spellings of an encrypted
    // column's constraints only exist once folded in (#1340).
    if !for_revert {
        validate_encrypted_fields(&fields, options)?;
        // Same for `{translatable}` (#1384): `--unique`/`--index`/`--searchable`/`--shard-key`
        // are folded in after `parse_fields`' cross-checks run.
        validate_translatable_fields(&fields, options)?;
    }
    let pascal_name = pascal(name);
    validate_enum_field_collisions(&pascal_name, &fields)?;
    // Read before the metadata: a `--default` literal is rendered per backend (#1924).
    let backend = detect_backend(project_root)?;
    let mut metadata = parse_model_metadata_for(backend, &fields, options)?;
    // `#[commentable(by = …)]` may only name a model that exists, or the generated file does
    // not compile (#1367).
    metadata.set_commentable_author(super::super::commentable::detect_author_model(project_root));

    // A UUID-keyed commentable model would not compile: the shared table stores
    // `commentable_id BIGINT` and the generated helpers take `parent_id: i64`.
    if options.id_type == IdType::Uuid && fields.iter().any(|f| f.kind.is_commentable()) {
        return Err(super::super::uuid_pk_commentable_unsupported_error());
    }
    // Every DSL field kind converts on SQLite (#1924). This catches a new kind without a
    // conversion before it is emitted as code that cannot compile.
    if backend == autumn_web::config::DatabaseBackend::Sqlite {
        super::super::reject_sqlite_unsupported_field_kinds(&fields)?;
    }
    // `--sharded` needs a `[[database.shards]]` topology, which
    // `DatabaseConfig::validate_backend_consistency` rejects for a SQLite primary, so no SQLite
    // app could boot the resource. `generate scaffold --sharded` routes through here too.
    if backend == autumn_web::config::DatabaseBackend::Sqlite && options.sharded {
        return Err(super::super::sqlite_sharded_unsupported_error());
    }

    let snake_name = snake(name);
    let table = pluralize(&snake_name);

    let schema_fields = augment_fields_for_soft_delete(&fields, options.soft_delete)?;

    // `lock_version` and every `--default` column are database-managed, so they are left out of
    // `New{Model}`. If nothing is left, its `Insertable` derive does not compile (#1318).
    // `metadata.defaults` holds both the `--default` columns and the lock column.
    //
    // Scoped to lock-version models: an all-`--default` or fieldless model emitted the same
    // struct before, and an existing test pins a fieldless `generate scaffold Post` failing at
    // compile time rather than at planning.
    if !for_revert {
        validate_lock_version_field(&fields, &options.defaults)?;
    }
    if !for_revert
        && lock_version_field(&fields).is_some()
        && fields
            .iter()
            .all(|f| metadata.defaults().contains_key(&f.name))
    {
        return Err(GenerateError::Config(format!(
            "this model has no insertable columns: `{LOCK_VERSION_COLUMN}` is managed by the \
             database (and so is every `--default` column), so the generated \
             New{pascal_name} struct would have no fields at all and the project would not \
             compile. Declare at least one ordinary column alongside `{LOCK_VERSION_COLUMN}`."
        )));
    }

    let mut plan = Plan::new(project_root);
    // `lock_version` is a magic column name (#1318): it opts into optimistic locking. Say so,
    // for someone who only wanted a counter with that name.
    if lock_version_field(&fields).is_some() {
        plan.warn(format!(
            "`{LOCK_VERSION_COLUMN}` opts this model into optimistic locking: the column is \
             managed by the database (excluded from New{pascal_name}, carried on \
             Update{pascal_name} as the expected version, defaulted to 0 in the migration) and \
             a scaffolded form carries it in a hidden field rather than an editable control. \
             Rename the column if you wanted an ordinary integer you set yourself."
        ));
    }
    // An encrypted column without key material boots but fails on first read or write (#1340),
    // so name the command and credential paths now.
    if let Some(warning) = encryption_key_material_warning(&fields) {
        plan.warn(warning);
    }
    check_reference_targets(
        &mut plan,
        project_root,
        &fields,
        &table,
        Some(options.id_type),
    )?;

    // ── Polymorphic comments (issue #1367) ─────────────────────────────────
    // `comments:commentable` also brings the shared comments table; without it `#[commentable]`
    // compiles and then fails at runtime with `relation "comments" does not exist`. On the
    // destroy path the field tokens are not repeated, so the model file is read instead.
    //
    // A model whose own table is `comments` collides with the shared table (#2283).
    if !for_revert
        && table == super::super::commentable::COMMENTS_TABLE
        && (fields.iter().any(|f| f.kind.is_commentable())
            || super::super::commentable::already_migrated(project_root))
    {
        return Err(GenerateError::Config(format!(
            "cannot create a `{table}` table for `{pascal_name}`: the shared table of \
             `comments:commentable` uses that name. A second `CREATE TABLE {table}` stops \
             `autumn migrate`. Use a different model name, for example `Remark`."
        )));
    }
    if fields.iter().any(|f| f.kind.is_commentable())
        || (for_revert
            && super::super::commentable::model_declares_commentable(project_root, &snake_name))
    {
        // On a revert the shared table stays as long as ANY other model still
        // declares `#[commentable]`: it is one table for all of them.
        let revert_would_orphan_another_model = for_revert
            && super::super::commentable::another_model_is_still_commentable(
                project_root,
                &snake_name,
            );
        let emitted = !revert_would_orphan_another_model
            && super::super::commentable::push_commentable_migration(
                &mut plan,
                project_root,
                timestamp,
                backend,
                for_revert,
            )?;
        if !for_revert {
            plan.warn(if emitted {
                format!(
                    "Added the shared `{table}` table. Every `#[commentable]` model \
                     attaches to it, so later models need no migration of their own. \
                     Mount the framework's comment routes once, e.g. \
                     `.nest(\"/comments\", autumn_web::commentable::router(Default::default()))\
                     .declare_plugin_routes(autumn_web::commentable::route_infos(\"/comments\"))`, \
                     and render a thread with \
                     `autumn_web::widgets::comment_thread`. Both need autumn-web's \
                     `widgets-social` feature (on by default).",
                    table = super::super::commentable::COMMENTS_TABLE,
                )
            } else {
                format!(
                    "Reusing the existing `{table}` table — the polymorphic comments table \
                     is shared across every `#[commentable]` model, so no migration was \
                     added for {pascal_name}.",
                    table = super::super::commentable::COMMENTS_TABLE,
                )
            });
            plan.warn(metadata.commentable_author.as_deref().map_or_else(
                || {
                    "This project has no `User` model, so the generated \
                     `#[commentable]` names no author model. Add `by = <AuthorModel>` \
                     (and `author_name = <column>`) once you have one — until then \
                     threads render authors as `user #id`."
                        .to_owned()
                },
                |author| {
                    format!(
                        "`#[commentable(by = {author}, ...)]` on the generated model \
                         names this app's author model. Add `author_name = <column>` \
                         to render display names instead of `user #id`."
                    )
                },
            ));
        }
    }

    // (a) `src/models/<snake>.rs` + `src/models/mod.rs`
    let models_dir = project_root.join("src").join("models");
    let model_file = models_dir.join(format!("{snake_name}.rs"));
    plan.create(
        model_file,
        render_model_file(
            &pascal_name,
            &table,
            &fields,
            &metadata,
            options.soft_delete,
            if options.sharded {
                options.shard_key.as_deref()
            } else {
                None
            },
            options.id_type,
            backend,
        ),
    );

    let mod_path = models_dir.join("mod.rs");
    let mod_existing = read_or_empty(&mod_path);
    plan.modify(
        mod_path.clone(),
        add_mod_declaration(&mod_existing, &snake_name),
    );
    plan.push_revert(crate::generate::emit::Revert::ModDecl {
        path: mod_path,
        name: snake_name,
    });

    // (b) Diesel migration
    let migration_dir_name = format!("{timestamp}_create_{table}");
    let migration_dir = project_root.join("migrations").join(&migration_dir_name);
    let table_sql = create_table_sql_with_metadata_and_id_for(
        backend,
        &table,
        &schema_fields,
        metadata.indexes(),
        metadata.defaults(),
        options.id_type,
    );
    let up_sql = if options.sharded {
        format!(
            "-- Sharded model: this migration runs against the control DB by default.\n\
             -- To apply to shards, run: autumn migrate --shard <name>\n\
             -- See: autumn migrate --help\n\
             {table_sql}"
        )
    } else {
        table_sql
    };
    // Full-text search (#1319, #1910) goes in the same migration: a `search_vector` generated
    // column + GIN index on Postgres, an external-content FTS5 table + triggers on SQLite.
    // Neither touches the model struct or schema.rs: the macro loads matched rows by id.
    let (up_sql, down_sql) = if metadata.searchable().is_empty() {
        (up_sql, drop_table_sql(&table))
    } else {
        let language = metadata.search_language().unwrap_or("english");
        let search_up = add_search_up_sql_for(backend, &table, language, metadata.searchable())?;
        let search_down = add_search_down_sql_for(backend, &table);
        (
            format!("{up_sql}\n{search_up}"),
            format!("{search_down}{}", drop_table_sql(&table)),
        )
    };
    // `position`-field maintenance triggers (#1358). Empty when there is no `position` field.
    let position_up = position_triggers_up_sql_for(backend, &table, &schema_fields);
    let position_down = position_triggers_down_sql_for(backend, &table, &schema_fields);
    let up_sql = if position_up.is_empty() {
        up_sql
    } else {
        format!("{up_sql}\n{position_up}")
    };
    let down_sql = if position_down.is_empty() {
        down_sql
    } else {
        format!("{position_down}{down_sql}")
    };
    // A polymorphic foreign key cannot cascade (#1367), so each commentable parent carries its
    // own cleanup trigger. Without it a deleted parent's comments would resurface under a new
    // record that reuses the id.
    let commentable_up = if fields.iter().any(|f| f.kind.is_commentable()) {
        super::super::commentable::parent_cleanup_sql(backend, &table, &pascal_name)
    } else {
        String::new()
    };
    let (up_sql, down_sql) = if commentable_up.is_empty() {
        (up_sql, down_sql)
    } else {
        (
            format!("{up_sql}{commentable_up}"),
            // Dropped before the table so the trigger never outlives its
            // target. The statement is backend-split: SQLite's DROP TRIGGER
            // takes no `ON <table>`.
            format!(
                "{}{down_sql}",
                super::super::commentable::parent_cleanup_down_sql(backend, &table)
            ),
        )
    };

    plan.create(migration_dir.join("up.sql"), up_sql);
    plan.create(migration_dir.join("down.sql"), down_sql);

    // (c) `src/schema.rs` entry
    let schema_path = project_root.join("src").join("schema.rs");
    let schema_existing = read_or_empty(&schema_path);
    plan.modify(
        schema_path.clone(),
        append_schema_table_with_id_for(
            backend,
            &schema_existing,
            &table,
            &schema_fields,
            options.id_type,
        ),
    );
    plan.push_revert(crate::generate::emit::Revert::SchemaTable {
        path: schema_path,
        table: table.clone(),
        expected_block: append_schema_table_with_id_for(
            backend,
            "",
            &table,
            &schema_fields,
            options.id_type,
        ),
    });

    // (d) `Cargo.toml` deps: `#[autumn_web::model]` expands to code naming `diesel`, `serde`,
    // `serde_json` and field crates such as `uuid`. Date and time fields name
    // `autumn_web::time`, so the app needs no direct `jiff` dependency.
    let mut deps: Vec<(&str, &str)> = model_deps(backend).to_vec();
    if metadata.has_validator_rules() {
        deps.push((
            "validator",
            "{ version = \"0.21\", features = [\"derive\"] }",
        ));
    }
    if schema_fields.iter().any(|f| f.kind.is_decimal()) {
        deps.push((
            "rust_decimal",
            match backend {
                DatabaseBackend::Postgres => {
                    "{ version = \"1\", features = [\"db-diesel2-postgres\", \"serde\"] }"
                }
                DatabaseBackend::Sqlite => "{ version = \"1\", features = [\"serde\"] }",
            },
        ));
        let existing_cargo_toml = read_or_empty(&project_root.join("Cargo.toml"));
        warn_if_existing_dep_missing_features(
            &mut plan,
            &existing_cargo_toml,
            "rust_decimal",
            decimal_dep_features(backend),
        );
    }
    plan_cargo_deps(
        &mut plan,
        project_root,
        &deps,
        &project_root.join("src/models"),
    );
    // A SQLite app links a different backend inside `autumn-web` too: the
    // `sqlite` feature flips `RuntimeConnection` and supplies the `SqliteUuid` /
    // `SqliteDecimal` conversions the model file names (issue #1924).
    if backend == DatabaseBackend::Sqlite {
        plan_autumn_web_feature(&mut plan, project_root, "sqlite");
    }

    // (e) Link the model and `schema` into `src/bin/seed.rs` when the project has one
    // (`autumn new --with-seed`), so `autumn seed --model M` finds its `#[model]` (#1718).
    plan_seed_bin_linking(&mut plan, project_root);

    // (f) `{translatable}` lowers to `autumn_web::i18n::Translated`, behind the non-default
    // `i18n` feature (#1384).
    if schema_fields.iter().any(Field::is_translatable) {
        plan_autumn_web_feature(&mut plan, project_root, "i18n");
    }

    Ok(plan)
}

/// Ensure `autumn-web`'s `features = [...]` list in the project `Cargo.toml`
/// contains `feature`, folding into any `Modify` action already staged for that
/// file so two planners cannot clobber each other's edit.
pub(super) fn plan_autumn_web_feature(plan: &mut Plan, project_root: &Path, feature: &str) {
    let cargo_path = project_root.join("Cargo.toml");
    let base = plan
        .actions
        .iter()
        .rev()
        .find_map(|a| match a {
            Action::Modify { path, contents } if path == &cargo_path => Some(contents.clone()),
            _ => None,
        })
        .unwrap_or_else(|| read_or_empty(&cargo_path));
    let updated = ensure_autumn_web_feature(&base, feature);
    if updated != base {
        plan.actions.retain(|a| a.path() != cargo_path);
        plan.modify(cargo_path, updated);
    }
    // Registered even when the feature was already present: `autumn destroy` recomputes this
    // plan after generation, when the edit is a no-op. `owner_dir` keeps the feature until the
    // last model is destroyed.
    plan.push_revert(Revert::CargoAutumnWebFeature {
        path: project_root.join("Cargo.toml"),
        feature: feature.to_owned(),
        owner_dir: Some(project_root.join("src/models")),
    });
}

/// Add a `Modify` action linking `src/models/` + `src/schema.rs` into
/// `src/bin/seed.rs` when that binary exists, unless it's already linked
/// (see [`link_models_into_seed_bin`]). A no-op — no action queued — when the
/// project has no seed binary or the declarations are already present, so a
/// plain non-`--with-seed` project's plan and output are unchanged.
pub(super) fn plan_seed_bin_linking(plan: &mut Plan, project_root: &Path) {
    let seed_path = project_root.join("src").join("bin").join("seed.rs");
    if !seed_path.exists() {
        return;
    }
    let existing = read_or_empty(&seed_path);
    let linked = link_models_into_seed_bin(&existing);
    if linked != existing {
        plan.modify(seed_path.clone(), linked);
    }
    // Recorded even when this run did not inject: `autumn destroy` deletes `src/models/mod.rs`
    // and `src/schema.rs` with the last model, which would leave these `#[path]` links
    // dangling. `owner_dir` fires the revert only when the last model is destroyed (#1718).
    if seed_path.exists() {
        plan.push_revert(crate::generate::emit::Revert::SeedBinLinks {
            path: seed_path,
            owner_dir: project_root.join("src").join("models"),
        });
    }
}
