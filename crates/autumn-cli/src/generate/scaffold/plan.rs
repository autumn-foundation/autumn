//! Build the file plan of `autumn generate scaffold`, and parse its options.

use std::collections::BTreeSet;
use std::path::Path;

use autumn_web::config::DatabaseBackend;

use crate::generate::dsl::{Field, IdType, parse_fields, randomized_equality_lookup_reason};
use crate::generate::emit::{Action, Plan, Revert};
use crate::generate::model::{
    ModelOptions, augment_fields_for_soft_delete, field_by_name, parse_model_metadata_for,
    plan_cargo_deps, plan_model_with_options,
};
use crate::generate::naming::{pascal, pluralize, snake};
use crate::generate::scaffold_i18n;
use crate::generate::schema_edit::{
    add_mod_declaration, ensure_autumn_web_feature, ensure_dependency_feature,
    ensure_dev_dependency_test_support, ensure_dev_dependency_tokio_test_features, update_main_rs,
};
use crate::generate::{GenerateError, ensure_project_root, read_or_empty};

use super::layout::has_shared_layout;
use super::main_rs::{
    HtmlRoutes, ResourceRoutes, append_submit_token_exempt_to_toml, main_route_entries,
};
use super::repository::render_repository_file;
use super::routes::render_routes_file;
use super::smoke::render_smoke_test;
use super::smoke_paths::{
    render_csv_export_smoke_test, render_csv_import_smoke_test,
    render_nested_write_path_smoke_test, render_trash_lifecycle_smoke_test,
};
use super::views::{
    has_attachment_fields, has_rich_text_fields, rich_text_fields, target_string_columns,
};
use super::{QuerySpec, SCAFFOLD_EXTRA_DEPS, ScaffoldOptions};

/// Shared implementation of [`plan_scaffold_with_options`]. `for_revert`
/// suppresses the generate-only shared-layout preflight so `autumn destroy
/// scaffold` (which recomputes this same plan before [`Plan::revert`]) can
/// remove generated files even in a project whose shared `pub fn layout` is
/// missing or renamed — a regression the preflight would otherwise introduce.
///
/// [`plan_scaffold_with_options`]: super::plan_scaffold_with_options
#[allow(clippy::too_many_lines)]
pub(super) fn plan_scaffold_with_options_impl(
    project_root: &Path,
    name: &str,
    field_tokens: &[String],
    timestamp: &str,
    options: &ScaffoldOptions,
    for_revert: bool,
) -> Result<Plan, GenerateError> {
    ensure_project_root(project_root)?;
    // Picks the SQLite or Postgres field types, dependencies and `autumn-web` features (#1924).
    let backend = crate::generate::detect_backend(project_root)?;
    // The `#[repository]` REST API is hard-coded to `i64` primary keys, so a UUID-keyed
    // scaffold would not compile. `generate model --id uuid` has no such limit.
    if options.model.id_type == IdType::Uuid {
        return Err(GenerateError::Config(
            "UUID primary keys are not yet supported for `generate scaffold`: the \
             generated `#[repository]` REST API is currently limited to i64 primary \
             keys. Use `generate model --id uuid` for the model and migration, or \
             omit `--id` to use the default BIGSERIAL key."
                .to_owned(),
        ));
    }
    // `--schema-org <Type>`: resolve the type first, and seed the fields from
    // it when none were given, so the model, migration and views all see the same columns.
    let schema_type = options
        .schema_org
        .as_deref()
        .map(crate::generate::schema_org::resolve_type)
        .transpose()?;
    if schema_type.is_none() && !options.schema_org_map.is_empty() {
        return Err(GenerateError::Config(
            "`--schema-org-map` needs `--schema-org <Type>`: it binds columns to that type's \
             properties."
                .to_owned(),
        ));
    }
    if let Some(t) = schema_type.filter(|_| options.api && !for_revert) {
        return Err(GenerateError::Config(format!(
            "`--schema-org {}` adds JSON-LD to the HTML show view, and `--api` renders no \
             views. Drop one of them.",
            t.name
        )));
    }
    let seeded_tokens;
    let field_tokens: &[String] = match schema_type {
        Some(t) if field_tokens.is_empty() => {
            seeded_tokens = crate::generate::schema_org::seed_field_tokens(t);
            if seeded_tokens.is_empty() {
                return Err(GenerateError::Config(format!(
                    "`--schema-org {}` with no fields: Google lists no required or recommended \
                     properties for `{}`, so there is nothing to seed. Give the fields; columns \
                     named after its properties (`autumn schema-org show {}`) are bound.",
                    t.name, t.name, t.name
                )));
            }
            &seeded_tokens
        }
        _ => field_tokens,
    };
    let mut fields = parse_fields(field_tokens)?;
    crate::generate::model::apply_unique_flags(&mut fields, &options.model.uniques)?;
    // A `{translatable}` column holds a per-locale container, but the CRUD form binds one
    // text input to the whole column: saving it would replace every other locale's value
    // (#1384). Skipped on revert, like every generate-only gate here, so destroy can still
    // remove the files.
    if let Some(f) = fields
        .iter()
        .filter(|_| !for_revert)
        .find(|f| f.is_translatable())
    {
        return Err(GenerateError::Config(format!(
            "a `{{translatable}}` field (`{}`) is not supported by `generate scaffold`: the \
             generated CRUD form binds one plain text input to the whole per-locale container, \
             so saving the form would replace every other locale's value. Use `generate model \
             {name} {}:...{{translatable}} ...` (which emits the model, schema and migration) \
             and write the per-locale edit view yourself — `post.title_localized()`, \
             `post.available_locales(\"title\")` and `post.set_title(locale, value)` are \
             generated for you.",
            f.name, f.name
        )));
    }
    if !options.api {
        validate_enum_field_names_against_routes_imports(&fields, &pascal(name))?;
    }
    // A `slug` field rekeys the HTML show/edit/update/delete routes off the slug (#1260,
    // `render_routes_file`'s `route_key`). Only the plain path is wired; the other variants
    // would keep keying off `id` or half-rekey and fail to compile.
    if fields.iter().any(|f| f.kind.is_slug()) {
        if options.live || options.live_validation {
            return Err(GenerateError::Config(
                "a `slug` field is not yet supported together with `--live`/`--live-validation`: \
                 the SSE live-list scaffold still keys its routes off `id`."
                    .to_owned(),
            ));
        }
        if options.model.sharded {
            return Err(GenerateError::Config(
                "a `slug` field is not yet supported together with `--sharded`: the sharded \
                 scaffold still keys its routes off `id`."
                    .to_owned(),
            ));
        }
        if has_attachment_fields(&fields) {
            return Err(GenerateError::Config(
                "a `slug` field is not yet supported alongside an `Attachment` field: the \
                 multipart create/update handlers still key their routes off `id`."
                    .to_owned(),
            ));
        }
        if fields.iter().any(|f| f.state_machine.is_some()) {
            return Err(GenerateError::Config(
                "a `slug` field is not yet supported alongside a `:states(...)` field: the \
                 transition handler still keys its route off `id`."
                    .to_owned(),
            ));
        }
    }
    // `--i18n` views call `t!(locale, "key")`, which needs a `Locale` extractor at the render
    // site (#1349). `--live`/`--live-validation` render outside a request, and `--belongs-to`
    // splices into the parent's `show` handler, whose signature this generator does not own.
    // Refuse rather than emit half-translated views.
    //
    // Skipped on revert (#1834). `--i18n` is a documented no-op under `--api`, which renders
    // no labels, so these refusals must not fire there either.
    if !for_revert && options.i18n && !options.api {
        let unsupported = if options.live {
            Some((
                "--live",
                "the SSE live list renders its rows from a `LiveFragment` impl outside any \
                 request, so no `Locale` extractor is in scope",
            ))
        } else if options.live_validation {
            Some((
                "--live-validation",
                "the inline-validation fragments re-render single form controls outside the \
                 handlers that carry the `Locale` extractor",
            ))
        } else if options.belongs_to.is_some() {
            Some((
                "--belongs-to",
                "the nested child list and inline create form are spliced into the parent \
                 resource's already-generated `show` handler, whose signature this scaffold \
                 does not own",
            ))
        } else {
            None
        };
        if let Some((variant, why)) = unsupported {
            return Err(GenerateError::Config(format!(
                "`--i18n` is not yet supported together with `{variant}`: {why}. Drop \
                 `{variant}` to get translatable views, or drop `--i18n` to keep the \
                 English-only scaffold."
            )));
        }
        // `Common` would key its labels under `common.*`, the shared chrome namespace.
        // Destroying it would strip keys every other resource uses, and `t!` checks keys at
        // compile time, so those resources would stop compiling.
        if snake(name) == "common" {
            return Err(GenerateError::Config(
                "`--i18n` cannot scaffold a resource named `Common`: its translation keys would \
                 land under `common.*`, the namespace reserved for the shared chrome every \
                 scaffolded resource reuses — destroying it later would take that chrome down \
                 with it and break every other `--i18n` resource. Rename the resource (e.g. \
                 `CommonSetting`), or drop `--i18n`."
                    .to_owned(),
            ));
        }
    }
    // A `lock_version` column turns the HTML `update` into a `WHERE lock_version = $expected`
    // write with a 409 re-render (#1318). Only the standard raw-diesel write is wired; the
    // other variants would emit a form that looks concurrency-safe while the write clobbers.
    //
    // `--api` emits no routes file, so it is exempt; the model's `#[lock_version]` still
    // makes the repository's JSON update conflict-check. Skipped on revert so an older
    // scaffold can still be destroyed (#1834).
    if !for_revert && !options.api && crate::generate::model::lock_version_field(&fields).is_some()
    {
        // `--live-validation` is supported: its `update` uses the same raw-diesel write.
        let unsupported = if options.live {
            Some((
                "--live",
                "the SSE live scaffold writes through the repository extractor, not the \
                 guarded `diesel::update(...).filter(lock_version.eq(...))` statement",
                "Drop `--live`",
            ))
        } else if options.model.sharded {
            Some((
                "--sharded",
                "the sharded scaffold writes through `Pg{Model}Repository::from_shard`, not \
                 the guarded `diesel::update(...).filter(lock_version.eq(...))` statement",
                "Drop `--sharded`",
            ))
        } else if has_attachment_fields(&fields) {
            Some((
                "an `attachment` field",
                "the multipart update handler saves the blob before the row write, so a \
                 rejected stale submit would leave an orphaned upload behind",
                "Drop the attachment column",
            ))
        } else if fields.iter().any(|f| f.kind.is_slug()) {
            // A slug scaffold keys `update` off the slug (#1260), and `(slug, lock_version)`
            // is not a stable row identity: a freed slug taken by a new row at version 0 would
            // let a stale submit commit over that unrelated record.
            Some((
                "a `slug` column",
                "a slug scaffold keys its update off the (editable, reusable) slug rather \
                 than the primary key, so `WHERE slug = ... AND lock_version = ...` does not \
                 identify a stable row — a renamed slug reclaimed by a new row would let a \
                 stale submit commit over that unrelated record",
                "Drop the slug column (the scaffold keys off `id`)",
            ))
        } else {
            None
        };
        if let Some((variant, why, remedy)) = unsupported {
            return Err(GenerateError::Config(format!(
                "a `lock_version` column is not yet supported together with {variant}: {why}. \
                 {remedy} to get the conflict-aware edit form, or rename the `lock_version` \
                 column if optimistic locking was not intended."
            )));
        }
    }

    // Resolved before planning the model, which renders it.
    let resolved_shard_key = resolve_shard_key(&fields, &options.model)?;
    let model_options_with_key = ModelOptions {
        shard_key: resolved_shard_key,
        ..options.model.clone()
    };
    let options_with_key = ScaffoldOptions {
        model: model_options_with_key,
        queries: options.queries.clone(),
        api: options.api,
        live: options.live,
        live_validation: options.live_validation,
        no_policy: options.no_policy,
        belongs_to: options.belongs_to.clone(),
        counter_cache: options.counter_cache,
        i18n: options.i18n,
        import: options.import,
        schema_org: options.schema_org.clone(),
        schema_org_map: options.schema_org_map.clone(),
    };
    let mut plan = if for_revert {
        crate::generate::model::plan_model_with_options_for_revert(
            project_root,
            name,
            field_tokens,
            timestamp,
            &options_with_key.model,
        )?
    } else {
        plan_model_with_options(
            project_root,
            name,
            field_tokens,
            timestamp,
            &options_with_key.model,
        )?
    };
    let mut metadata = parse_model_metadata_for(backend, &fields, &options_with_key.model)?;
    // `by` is emitted only when the author model exists (#1367).
    metadata.set_commentable_author(crate::generate::commentable::detect_author_model(
        project_root,
    ));
    // A `--default` column is dropped from `form_fields` and the `New{Pascal}` insert struct,
    // so a slug cannot derive `from:` it. `validate_slug_fields` cannot catch this: the
    // `--default` metadata is first visible here.
    if let Some(slug) = fields.iter().find(|f| f.kind.is_slug())
        && let Some(from) = slug.constraints.from.as_deref()
        && metadata.defaults().contains_key(from)
    {
        return Err(GenerateError::Config(format!(
            "slug field '{}' derives `from:{from}`, but '{from}' has a `--default` value and \
             is dropped from the generated New{{Pascal}} insert struct — slug can't read it \
             at create time",
            slug.name
        )));
    }
    let queries = parse_query_specs(&fields, &options_with_key.queries, for_revert, backend)?;
    let form_fields = fields
        .iter()
        .filter(|field| !metadata.defaults().contains_key(&field.name))
        .cloned()
        .collect::<Vec<_>>();
    // A lock-only insert struct is already refused by `plan_model_with_options` (#1318).
    let pascal_name = pascal(name);
    let snake_name = snake(name);
    let plural = pluralize(&snake_name);

    // ── Parent/child nesting (#1323) ──
    // `--belongs-to Post` nests the routes and injects a children list and inline create
    // form into the parent's `show` view. `None` for a flat scaffold.
    let nesting = crate::generate::nested::resolve(
        project_root,
        &plural,
        &fields,
        &options_with_key,
        for_revert,
    )?;

    // The earlier `--belongs-to` refusal reads only the command line, but `resolve` also
    // recovers a nesting from the parent's routes-file markers when the flag is not repeated
    // (#1349). This second gate catches that case. The early gate stays so the typed flag is
    // refused before `resolve` can fail for an unrelated reason.
    if !for_revert
        && options_with_key.i18n
        && !options_with_key.api
        && let Some(n) = nesting.as_ref()
    {
        return Err(GenerateError::Config(format!(
            "`--i18n` is not yet supported for a nested resource, and {plural} is still nested \
             under {parent}: src/routes/{parent}.rs renders their children section, which is \
             where this run recovered the relationship from (`--belongs-to` is typed once, so \
             a later `--force` rarely repeats it). The nested child list and inline create form \
             are spliced into {parent}.rs's already-generated `show` handler, whose signature \
             this scaffold does not own — so those views would stay hardcoded English while the \
             rest of the module was translated. Drop `--i18n` to regenerate the nested scaffold \
             as it is, or `autumn destroy scaffold {name} …` first (that removes the \
             parent-side section from src/routes/{parent}.rs) and scaffold it flat with \
             `--i18n`. Nothing has been written.",
            parent = n.parent_plural,
        )));
    }

    // ── Counter cache (#1325) ──
    // `--counter-cache` maintains `{parent}.{child}_count` from the child's `belongs_to`, so
    // it needs `--belongs-to`.
    if options_with_key.counter_cache {
        let Some(n) = nesting.as_ref() else {
            return Err(GenerateError::Config(
                "`--counter-cache` requires `--belongs-to <Parent>`: the counter is \
                 maintained by this resource's `belongs_to` leg, and the parent \
                 named there is the table the `{child}_count` column goes on"
                    .to_owned(),
            ));
        };
        // The migration is pushed on revert too: that is how `Plan::revert` finds the directory
        // to remove. Only the warning is generate-only.
        crate::generate::counter_cache::push_counter_cache_migration(
            &mut plan,
            project_root,
            timestamp,
            &snake_name,
            &n.parent_plural,
        );
        if !for_revert {
            crate::generate::counter_cache::push_counter_cache_warning(
                &mut plan,
                &snake_name,
                &n.parent_pascal,
                &n.parent_plural,
            );
        }
        // Opt the child model in. Its file is a pending `Create` in this plan, so rewrite those
        // contents rather than touching the disk twice.
        let model_path = project_root
            .join("src")
            .join("models")
            .join(format!("{snake_name}.rs"));
        for action in &mut plan.actions {
            if let crate::generate::emit::Action::Create { path, contents } = action
                && path == &model_path
            {
                *contents = crate::generate::counter_cache::add_counter_cache_to_model_source(
                    contents,
                    &pascal_name,
                    &n.parent_pascal,
                    &n.parent_snake,
                    &n.parent_plural,
                );
            }
        }
    }

    // Polymorphic comments (#1367): the model plan already adds the shared `comments`
    // migration and its warnings. Do not add them again here.

    // ── Record-level authorization (#1125) ──
    let policy_on = !options_with_key.api && !options_with_key.no_policy;
    let owner_column = {
        let columns: Vec<String> = fields.iter().map(|f| f.name.clone()).collect();
        let user_refs: Vec<String> = fields
            .iter()
            .filter(|f| f.kind.is_reference() && f.reference_table().as_deref() == Some("users"))
            .map(|f| f.name.clone())
            .collect();
        crate::generate::policy::detect_owner_column(&columns, &user_refs).map(|name| {
            // A nullable owner column is `Option<i64>`; the policy compares option-to-option.
            let nullable = fields
                .iter()
                .find(|f| f.name == name)
                .is_some_and(|f| f.nullable);
            crate::generate::policy::OwnerColumn { name, nullable }
        })
    };
    // Every variant record-authorizes its mutating handlers whenever a policy is generated
    // (#1830). With no owner column the policy allows any authenticated user, so a fresh
    // scaffold never 403s; the policy is the one place to tighten the rule.
    let authorize_routes = policy_on;
    // Whether the index is owner-scoped. Without an owner column there is nothing to filter on.
    let owner_authorizes = policy_on && owner_column.is_some();
    // The standard (non-live, non-sharded) owner path. Gates the cross-user 403 smoke test,
    // which needs an owner column and the plain diesel runtime.
    let authorize_wiring = owner_authorizes
        && !options_with_key.model.sharded
        && !options_with_key.live
        && !options_with_key.live_validation;

    // Owner-scoped search uses the macro's `search_page_scoped` on the standard path (#1841).
    // The sharded path still searches through the unscoped `search_page`, which would leak
    // other users' rows. Live variants disable search, so only owner-scoped
    // `--sharded --searchable` is refused.
    if !options_with_key.model.searchable.is_empty()
        && owner_authorizes
        && options_with_key.model.sharded
        && !options_with_key.live
        && !options_with_key.live_validation
    {
        return Err(GenerateError::Config(format!(
            "`--searchable` is not yet supported for owner-scoped `--sharded` models: the \
             sharded index/search run per-shard through the UNSCOPED `search_page`, so the \
             generated `GET /{plural}/search` endpoint would expose other users' rows in the \
             same shard that the `#[secured]` index view filters out (owner column `{owner}`). \
             Drop `--sharded` (the standard Db path supports owner-scoped search), remove \
             `--searchable`, drop the owner column, or pass `--no-policy` to opt out of owner \
             scoping. Track: owner-scoped FTS for sharded repositories (follow-up to #1841).",
            owner = owner_column.as_ref().map_or("user_id", |o| o.name.as_str()),
        )));
    }

    // `references` columns whose target model is not in the project (same test as
    // `check_reference_targets`). The id select (#1135) needs the target's `src/schema.rs`
    // entry, so these fall back to a numeric id input to keep the output compiling. A
    // self-reference is never missing: its schema entry is being generated now.
    let missing_reference_targets: BTreeSet<String> = form_fields
        .iter()
        .filter(|f| f.kind.is_reference())
        .filter_map(|f| {
            let table = f.reference_table()?;
            if table == plural {
                return None;
            }
            let base = f.name.strip_suffix("_id").unwrap_or(&f.name);
            if crate::generate::model::model_file_exists(project_root, &table, base) {
                None
            } else {
                Some(f.name.clone())
            }
        })
        .collect();
    if !options_with_key.api && !options_with_key.live_validation {
        for f in form_fields.iter().filter(|f| f.kind.is_reference()) {
            if !missing_reference_targets.contains(&f.name) {
                continue;
            }
            let Some(table) = f.reference_table() else {
                continue;
            };
            let base = f.name.strip_suffix("_id").unwrap_or(&f.name);
            plan.warn(format!(
                "'{}' will render as a plain numeric id input in the generated form: \
                 without the '{base}' model, table '{table}' has no `src/schema.rs` entry \
                 to load select options from. Generate the '{base}' model first (or re-run \
                 this scaffold once it exists) to get a select of {table} ids instead.",
                f.name
            ));
        }
    }
    // A `{label:col}` that is not a string column on the target would not compile, so
    // `resolve_reference_display` falls back to the default display column. Warn that the
    // label was ignored. Skipped for a missing target, which was already warned about.
    for f in form_fields.iter().filter(|f| f.kind.is_reference()) {
        if missing_reference_targets.contains(&f.name) {
            continue;
        }
        let Some(label) = &f.constraints.label else {
            continue;
        };
        let base = f.name.strip_suffix("_id").unwrap_or(&f.name);
        // A self-reference reads its columns from the in-flight fields, not the disk.
        let columns = target_string_columns(project_root, f, &plural, &form_fields);
        if !columns.iter().any(|(c, _)| c == label) {
            let detail = if columns.is_empty() {
                format!("the '{base}' model has no string columns")
            } else {
                format!(
                    "the '{base}' model's string columns are: {}",
                    columns
                        .iter()
                        .map(|(c, _)| c.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            plan.warn(format!(
                "reference label '{label}' on '{}' is not a usable string column ({detail}); \
                 falling back to the default display column (its raw id when there is none).",
                f.name
            ));
        }
    }

    let repos_dir = project_root.join("src").join("repositories");
    plan.create(
        repos_dir.join(format!("{snake_name}.rs")),
        render_repository_file(
            &pascal_name,
            &snake_name,
            &queries,
            options_with_key.model.soft_delete,
            options_with_key.api,
            options_with_key.model.sharded,
            options_with_key.live,
            !options_with_key.model.searchable.is_empty(),
            // `owner = <col>` only on the standard owner path, whose index and search call
            // the scoped methods (#1841).
            authorize_wiring
                .then(|| owner_column.as_ref().map(|o| o.name.as_str()))
                .flatten(),
            // The macro rejects `position(...)` together with `sharded` (#1358).
            (!options_with_key.model.sharded)
                .then(|| fields.iter().find(|f| f.kind.is_position()))
                .flatten(),
        ),
    );
    let repo_mod_path = repos_dir.join("mod.rs");
    plan.modify(
        repo_mod_path.clone(),
        add_mod_declaration(&read_or_empty(&repo_mod_path), &snake_name),
    );
    plan.push_revert(Revert::ModDecl {
        path: repo_mod_path,
        name: snake_name.clone(),
    });

    // Destroying a parent deletes the module its nested children import and leaves their
    // routes mounted. Refuse explicitly, naming them, so `--force` cannot push it through.
    if for_revert && !options_with_key.api {
        let dependents = crate::generate::nested::children_nested_under(project_root, &plural);
        if !dependents.is_empty() {
            return Err(GenerateError::Config(format!(
                "{} nested under {plural}, and src/routes/{plural}.rs renders their children \
                 section. Destroying {plural} now would delete the module they import \
                 (`crate::routes::{plural}::paths`, `schema::{plural}`) and leave their \
                 nested routes mounted. Destroy {} first — that also removes the section from \
                 src/routes/{plural}.rs — then destroy {plural}.",
                if dependents.len() == 1 {
                    format!("{} is", dependents[0])
                } else {
                    format!("{} are", dependents.join(", "))
                },
                dependents.join(", "),
            )));
        }
    }

    // Parents this resource is nested under, from the `// autumn:nested:<plural>` markers on
    // disk (#1323). On destroy this is the only evidence when `--belongs-to` is not repeated;
    // it drives the parent-side cleanup and the `main.rs` unmounting below.
    let nested_parents = if options_with_key.api {
        Vec::new()
    } else {
        crate::generate::nested::parents_carrying_child(project_root, &plural)
    };

    // Warn when the nesting came from markers, not the command line.
    if let Some(n) = nesting.as_ref()
        && n.inferred
        && !for_revert
    {
        plan.warn(format!(
            "src/routes/{parent}.rs still nests {plural} (a `--belongs-to {pascal}` \
             scaffold), so the regenerated module keeps its nested routes. Pass \
             `--belongs-to {pascal}` to make that explicit, or \
             `autumn destroy scaffold {name} …` first to un-nest.",
            parent = n.parent_plural,
            pascal = n.parent_pascal,
        ));
    }
    if !options_with_key.api {
        // Only standard scaffolds call the shared `crate::layout`; live variants emit their
        // own (the renderer's `shared_layout`). Skipped on revert so destroy can clean up
        // (#1834).
        if !options_with_key.live && !options_with_key.live_validation && !for_revert {
            // Fail early when `src/main.rs` lacks the shared `pub fn layout` the views call
            // (#1130).
            let main_for_layout_check = project_root.join("src").join("main.rs");
            let main_src = match std::fs::read_to_string(&main_for_layout_check) {
                Ok(src) => src,
                // Absent `main.rs` reaches the actionable message below.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(GenerateError::Io(e)),
            };
            // The routes call the 4-arg `crate::layout(title, current_path, flash, content)`;
            // an older 2-arg layout would pass a presence check and then fail to compile.
            if !has_shared_layout(&main_src) {
                return Err(GenerateError::Config(
                    "`autumn generate scaffold` requires a shared `pub fn layout` in src/main.rs \
                     so the generated views can render through \
                     `crate::layout(title, current_path, flash, content)` (4 args). Run this inside \
                     an app created by `autumn new`, or add a shared \
                     `pub fn layout(title: &str, current_path: &str, flash: maud::Markup, content: maud::Markup) -> maud::Markup` \
                     to src/main.rs and re-run. (Use `--api` to scaffold JSON-only endpoints that need no layout.)"
                        .to_owned(),
                ));
            }
        }
        let routes_dir = project_root.join("src").join("routes");
        let own_routes_path = routes_dir.join(format!("{plural}.rs"));
        // If this resource is a parent, its `show` carries injected children sections (#1323)
        // that the flat template does not render. They are re-applied onto the fresh render so a
        // `--force` regeneration does not drop them, the only record of the relationship.
        let previous_own_routes = if for_revert {
            String::new()
        } else {
            read_or_empty(&own_routes_path)
        };
        // Every user-facing view string goes through `labels` (#1349). With `--i18n` off it
        // returns the literal; with it on, a `t!(locale, "key")` lookup whose key and English
        // text are recorded for the bundle back-fill below.
        let labels = scaffold_i18n::ViewLabels::new(options_with_key.i18n);
        // The show view's JSON-LD (`--schema-org`). The type is bound against every column,
        // `created_at` included, since the JSON-LD reads the stored row, not the form.
        let json_ld_fn = match schema_type {
            Some(t) => {
                let columns = crate::generate::schema_org::Column::from_fields(&fields);
                let bindings =
                    crate::generate::schema_org::bind(t, &columns, &options.schema_org_map)?;
                if !for_revert && !bindings.iter().any(|b| b.column != "created_at") {
                    return Err(GenerateError::Config(format!(
                        "`--schema-org {}`: no column matches a `{}` property, so the JSON-LD \
                         would be empty. Name columns after its properties (`autumn schema-org \
                         show {}`), or bind them with `--schema-org-map column=property`.",
                        t.name, t.name, t.name
                    )));
                }
                crate::generate::schema_org::render_json_ld_fn(
                    t,
                    &bindings,
                    &pascal_name,
                    &snake_name,
                )
            }
            None => None,
        };
        let fresh_own_routes = render_routes_file(
            project_root,
            &pascal_name,
            &snake_name,
            &plural,
            &form_fields,
            &fields,
            options_with_key.model.sharded,
            options_with_key.model.soft_delete,
            options_with_key.model.id_type,
            options_with_key.live,
            options_with_key.live_validation,
            metadata.validations(),
            &missing_reference_targets,
            authorize_routes,
            owner_column.as_ref().map(|o| o.name.as_str()),
            &options_with_key.model.searchable,
            nesting.as_ref(),
            options_with_key.import,
            &labels,
            backend,
            json_ld_fn.as_deref(),
        );
        let own_routes =
            crate::generate::nested::reapply_children(&previous_own_routes, &fresh_own_routes)
                .map_err(|refused| {
                    GenerateError::Config(format!(
                        "{} nested under {plural}, but this run re-renders src/routes/{plural}.rs \
                     into a shape their children section cannot be put back into (a \
                     `--sharded` parent holds a `ShardedDb` the section cannot borrow; \
                     `--live` and `--api` reshape the `show` view it renders in). Re-running \
                     would silently drop the children list. Destroy {} first — that removes \
                     the section — then regenerate {plural}. Nothing has been written.",
                        if refused.len() == 1 {
                            format!("{} is", refused[0])
                        } else {
                            format!("{} are", refused.join(", "))
                        },
                        refused.join(", "),
                    ))
                })?;
        plan.create(own_routes_path, own_routes);

        // Back-fill the default bundle with every key the views reference and wire the project
        // so the lookups resolve (#1349). `t!` checks keys at compile time, so a missing key is
        // a `compile_error!`. `labels.used_keys()` is exactly the set the render emitted, so
        // `autumn i18n check` finds nothing unused.
        let autumn_toml_path_for_i18n = project_root.join("autumn.toml");
        // `ChangesetForm` looks up this key: `autumn_web::form::NUL_CHARACTER_MESSAGE_KEY` (#2439).
        labels.framework_key(
            scaffold_i18n::NUL_MESSAGE_KEY,
            scaffold_i18n::NUL_MESSAGE_ENGLISH,
        );
        let referenced_keys = labels.used_keys();
        if labels.enabled() && !referenced_keys.is_empty() {
            // Write to the bundle the app resolves through (`default_locale`, `dir`), not a
            // hardcoded `i18n/en.ftl`; keys elsewhere would render as raw placeholders.
            let (configured_locale, configured_dir) =
                scaffold_i18n::configured_i18n(&read_or_empty(&autumn_toml_path_for_i18n));
            let default_locale = configured_locale.unwrap_or_else(|| "en".to_owned());
            let i18n_dir = configured_dir.unwrap_or_else(|| "i18n".to_owned());
            let ftl_path = project_root
                .join(&i18n_dir)
                .join(format!("{default_locale}.ftl"));
            // Not `read_or_empty`: an unreadable bundle read as `""` would be overwritten with a
            // fresh English file, losing its translations.
            let existing_ftl = match std::fs::read_to_string(&ftl_path) {
                Ok(contents) => contents,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => {
                    return Err(GenerateError::Config(format!(
                        "cannot read the existing i18n bundle at {}: {e}. Refusing to continue \
                         — merging would replace it with a freshly generated file and lose \
                         whatever translations it holds. Fix the file (it must be UTF-8 and \
                         readable) and re-run.",
                        ftl_path.display()
                    )));
                }
            };
            // Reconciling against the new render prunes keys for dropped fields, but hand-written
            // code may still call one, and `t!` rejects a missing key at compile time. Keep those.
            // The scan reads the plan's pending contents, so this resource's fresh routes count,
            // not the superseded file on disk.
            let pending = crate::generate::emit::pending_contents(&plan);
            let surviving_scan =
                crate::generate::emit::scan_surviving_sources(project_root, &[], &pending);
            let still_referenced =
                crate::generate::emit::keys_still_referenced_in(&surviving_scan, &existing_ftl);
            let merged = scaffold_i18n::merge_en_ftl_keeping(
                &existing_ftl,
                &pascal_name,
                &snake_name,
                &referenced_keys,
                &still_referenced,
            );
            if merged != existing_ftl {
                // `create` for a new file, so the plan's collision check covers it.
                if existing_ftl.is_empty() && !ftl_path.exists() {
                    plan.create(ftl_path.clone(), merged);
                } else {
                    plan.modify(ftl_path.clone(), merged);
                }
            }
            // `t!`'s compile-time check does not read `autumn.toml`: it uses `AUTUMN_I18N_FILE`,
            // else `$CARGO_MANIFEST_DIR/i18n/$AUTUMN_I18N_DEFAULT_LOCALE.ftl` (locale default
            // `en`), and skips the check when that file is absent. If that bundle exists and
            // differs from the runtime one, it needs the same keys or `cargo check` fails. An
            // absent one is left absent.
            let mut extra_revert_paths: Vec<std::path::PathBuf> = Vec::new();
            let macro_env = scaffold_i18n::MacroEnv::resolve(project_root);
            if let Some(validator_path) =
                scaffold_i18n::validator_bundle_path(project_root, &macro_env)
                && validator_path != ftl_path
            {
                // Fallible read, as for the runtime bundle above.
                let base = match std::fs::read_to_string(&validator_path) {
                    Ok(contents) => contents,
                    Err(e) => {
                        return Err(GenerateError::Config(format!(
                            "cannot read the i18n bundle at {}: {e}. Refusing to continue — it \
                             is the file `t!`'s compile-time key check reads, so it has to be \
                             kept in step, and merging would replace it with a freshly \
                             generated file and lose whatever translations it holds. Fix the \
                             file (it must be UTF-8 and readable) and re-run.",
                            validator_path.display()
                        )));
                    }
                };
                // The same preserving merge, against this file's own definitions: a key kept in
                // the runtime bundle for hand-written callers must survive here too, or their
                // compile-time check fails.
                let still_referenced_here =
                    crate::generate::emit::keys_still_referenced_in(&surviving_scan, &base);
                let merged = scaffold_i18n::merge_en_ftl_keeping(
                    &base,
                    &pascal_name,
                    &snake_name,
                    &referenced_keys,
                    &still_referenced_here,
                );
                if merged != base {
                    plan.modify(validator_path.clone(), merged);
                }
                extra_revert_paths.push(validator_path);
            }

            // Destroy removes only this resource's marker-bounded block. `common.*` and the file
            // survive: siblings reuse the chrome, and `.i18n_auto()` panics if the default
            // bundle is missing. Every locale bundle is reverted, since translators copy the
            // default one and `autumn i18n check --strict` fails on leftover unused keys.
            let mut revert_paths: std::collections::BTreeSet<std::path::PathBuf> =
                scaffold_i18n::locale_bundles(project_root, &i18n_dir)
                    .into_iter()
                    .collect();
            // The scan above only sees files on disk; this run may be creating the default one.
            revert_paths.insert(ftl_path.clone());
            revert_paths.extend(extra_revert_paths);
            for path in revert_paths {
                plan.push_revert(Revert::I18nFtlKeys {
                    path,
                    pascal: pascal_name.clone(),
                    snake: snake_name.clone(),
                });
            }

            // Other locales get the new keys as untranslated, which `--strict` fails on. Warn
            // instead of filling them with English, which would hide the gap.
            let other_locales: Vec<String> = scaffold_i18n::locale_bundles(project_root, &i18n_dir)
                .into_iter()
                .filter(|path| path != &ftl_path)
                .filter_map(|path| {
                    path.file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                })
                .collect();
            if !other_locales.is_empty() {
                plan.warn(format!(
                    "{} new key(s) were written to {}. {} still needs them translated — \
                     `autumn i18n check --strict` reports them as untranslated until it does.",
                    referenced_keys.len(),
                    ftl_path.display(),
                    other_locales.join(", "),
                ));
            }

            // The `i18n` Cargo feature is enabled further down: `plan_cargo_deps` rebuilds its
            // Cargo.toml action from disk, so an edit made here would be dropped.

            // A profile overlay can repoint i18n, so the bundle written here may not be the one a
            // deploy loads. Name the paths rather than write English into another bundle.
            for (profile, path) in scaffold_i18n::profile_i18n_overrides(
                &read_or_empty(&autumn_toml_path_for_i18n),
                &i18n_dir,
                &default_locale,
            ) {
                plan.warn(format!(
                    "`[profile.{profile}.i18n]` points at `{path}`, not the `{}` this scaffold \
                     wrote. Add the same keys there (or an `{profile}` fallback chain that \
                     reaches the base bundle) — the app loads the layered config at startup, and \
                     `.i18n_auto()` PANICS when the resolved default locale's file is missing.",
                    ftl_path.display()
                ));
            }

            // The same for a standalone `autumn-<profile>.toml`, which is merged last and has
            // no `[profile.*.i18n]` section for the scan above to find.
            let profile_files: Vec<(String, String)> = std::fs::read_dir(project_root)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    let name = path.file_name()?.to_str()?;
                    let profile = name.strip_prefix("autumn-")?.strip_suffix(".toml")?;
                    Some((profile.to_owned(), read_or_empty(&path)))
                })
                .collect();
            for (profile, path) in scaffold_i18n::profile_file_i18n_overrides(
                &profile_files,
                &i18n_dir,
                &default_locale,
            ) {
                plan.warn(format!(
                    "`autumn-{profile}.toml` points i18n at `{path}`, not the `{}` this scaffold \
                     wrote — and that file is layered LAST, so it wins over `autumn.toml`. Add \
                     the same keys there (or a fallback chain that reaches the base bundle) — \
                     `.i18n_auto()` PANICS at startup when the resolved default locale's file is \
                     missing.",
                    ftl_path.display()
                ));
            }

            // `.i18n_auto()` panics when the default bundle is missing, and the `autumn new`
            // Dockerfile copies no `i18n/` directory.
            let dockerfile_path = project_root.join("Dockerfile");
            if dockerfile_path.exists() {
                let base = read_or_empty(&dockerfile_path);
                // A moved `dir` leaves the old `COPY` lines behind, and `COPY` fails the build
                // once its source is gone.
                if let Some(stale) = scaffold_i18n::stale_dockerfile_i18n_dir(&base, &i18n_dir) {
                    plan.warn(format!(
                        "Dockerfile still copies `{stale}/` — the locale directory an earlier \
                         scaffold wired in — while `[i18n] dir` now resolves to `{i18n_dir}/`. \
                         Both stages have been given `{i18n_dir}/`; remove the `{stale}/` lines \
                         by hand. Left in place they fail the image build outright once \
                         `{stale}/` is gone from the build context."
                    ));
                }
                match scaffold_i18n::ensure_dockerfile_i18n_copy(&base, &i18n_dir) {
                    Some(updated) if updated != base => {
                        plan.modify(dockerfile_path, updated);
                    }
                    Some(_) => {}
                    None => plan.warn(format!(
                        "Dockerfile has no `COPY migrations` line to anchor on, so the \
                         `{i18n_dir}/` directory was not added to it. Copy `{i18n_dir}/` into \
                         both the builder and runtime stages by hand — the app calls \
                         `.i18n_auto()`, which PANICS at startup if the default locale's \
                         `.ftl` is missing from the image."
                    )),
                }
            }

            // Add `[i18n]` only when `autumn.toml` exists and does not configure i18n already.
            let autumn_toml_path = autumn_toml_path_for_i18n;
            if autumn_toml_path.exists() {
                let base = plan
                    .actions
                    .iter()
                    .rev()
                    .find_map(|a| match a {
                        Action::Modify { path, contents } if path == &autumn_toml_path => {
                            Some(contents.clone())
                        }
                        _ => None,
                    })
                    .map_or_else(
                        || {
                            // Fallible read: `read_or_empty` would let the `Modify` below
                            // overwrite an unreadable `autumn.toml`.
                            match std::fs::read_to_string(&autumn_toml_path) {
                                Ok(src) => Ok(src),
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                    Ok(String::new())
                                }
                                Err(e) => Err(GenerateError::Io(e)),
                            }
                        },
                        Ok,
                    )?;
                let updated = scaffold_i18n::ensure_i18n_config_block(&base);
                if updated != base {
                    plan.actions.retain(|a| a.path() != autumn_toml_path);
                    plan.modify(autumn_toml_path, updated);
                }
            }
        }

        let route_mod_path = routes_dir.join("mod.rs");
        plan.modify(
            route_mod_path.clone(),
            add_mod_declaration(&read_or_empty(&route_mod_path), &plural),
        );
        plan.push_revert(Revert::ModDecl {
            path: route_mod_path,
            name: plural.clone(),
        });

        // The parent's `show` view gains a children list and inline create form (#1323). The
        // edit is marker-delimited, so it is idempotent and `autumn destroy` can take it back
        // out (#1048).
        if let Some(n) = nesting.as_ref()
            && !for_revert
        {
            let parent_routes = routes_dir.join(format!("{}.rs", n.parent_plural));
            if let Ok(parent_src) = std::fs::read_to_string(&parent_routes) {
                plan.modify(
                    parent_routes,
                    crate::generate::nested::inject_into_parent_show(&parent_src, &plural),
                );
            }
        }
        // Destroy-side cleanup keys off the markers on disk, not a repeated `--belongs-to`, so
        // no `children_section(…)` call is left dangling in the parent.
        for parent_routes in &nested_parents {
            plan.push_revert(Revert::NestedChildSection {
                path: parent_routes.clone(),
                child_plural: plural.clone(),
            });
        }
    }

    // The main.rs registration is folded into the shared `updated` content below: a second
    // `Modify` on main.rs, computed from disk, would clobber the route wiring.
    if policy_on {
        crate::generate::policy::push_policy_files(
            &mut plan,
            project_root,
            &pascal_name,
            &snake_name,
            &plural,
            owner_column.as_ref(),
            // Scaffold always writes the per-resource `src/models/<snake>.rs` layout.
            &format!("crate::models::{snake_name}::{pascal_name}"),
        );
    }

    // Each `*_enabled` gate below must match its gate in `render_routes_file` (plus `--api`,
    // which emits no routes module), or main.rs would mount a route the module never emitted.
    //
    // Bulk select and `POST /{plural}/bulk_delete` (#1312).
    let bulk_delete_enabled = !options_with_key.api
        && !options_with_key.live
        && !options_with_key.live_validation
        && !options_with_key.model.sharded;
    // `CsvSchema` impl and `GET /{plural}/export.csv` (#1315). Spelled out rather than reusing
    // `authorize_wiring`, which serves the smoke test and may change for it. The two locals
    // mirror `render_routes_file`'s two index branches (`owner_scoped_index` is
    // `owner_authorizes`); one expression would trip clippy's `nonminimal_bool`.
    let owner_scoped_standard_export = owner_authorizes
        && !options_with_key.model.sharded
        && !options_with_key.live
        && !options_with_key.live_validation;
    let plain_export =
        !owner_authorizes && !options_with_key.live && !options_with_key.model.sharded;
    let export_enabled = !options_with_key.api && (owner_scoped_standard_export || plain_export);
    // CSV import, `GET`/`POST /{plural}/import` (#1393). It decodes rows against the export's
    // `CsvSchema`, so it needs `export_enabled`.
    //
    // An `#[encrypted]` column is left out of the export (#1340) but required by the form, so
    // every imported row would fail to decode. Read from `form_fields`, so a `--default`ed
    // encrypted column, which the form also lacks, does not block the import.
    let encrypted_form_column = form_fields
        .iter()
        .find(|f| f.is_encrypted())
        .map(|f| f.name.clone());
    // A form with no settable column decodes any row, so any upload would commit as blank
    // records. Happens when every column is an `Attachment` or `--default`ed.
    let settable_import_columns = form_fields
        .iter()
        .filter(|f| !f.kind.is_attachment())
        .count();
    let import_enabled = options_with_key.import
        && export_enabled
        && encrypted_form_column.is_none()
        && settable_import_columns > 0;
    // Explain a gated-off `--import` rather than silently emitting no route.
    if options_with_key.import && !import_enabled {
        // One arm per way the gate can be false, each naming what to drop.
        let reason =
            if export_enabled && encrypted_form_column.is_none() && settable_import_columns == 0 {
                "no column on this model can be set from a CSV — every column is an \
             Attachment or `--default`ed — so an import could only ever \
             create rows of database defaults, and a file with any header at all \
             would decode into them. Add a column the form carries, or drop \
             --import."
            } else if let Some(column) = encrypted_form_column.as_deref() {
                &format!(
                    "`{column}` is an at-rest #[encrypted] column, which the CSV export \
                 omits (issue #1340 — the model holds plaintext) but the generated \
                 form requires, so every imported row would fail to decode. Drop \
                 #[encrypted] from `{column}`, or import that column through a \
                 hand-written route"
                )
            } else if options_with_key.api {
                "an --api scaffold renders no HTML views, so there is no upload form to \
             render and no CsvSchema impl to decode rows against. Drop --api for an \
             HTML resource"
            } else if options_with_key.model.sharded {
                "a sharded repository pins every write to the shard it is handed, so a \
             bulk import would land wherever the request happened to route. Drop \
             --sharded"
            } else if options_with_key.live {
                "a --live index runs `repo.page` behind an SSE island rather than the \
             `ListQuery` list the CSV schema is emitted for. Drop --live"
            } else if owner_authorizes && options_with_key.live_validation {
                "an owner-scoped --live-validation index runs a hand-written \
             owner-filtered query rather than a scoped repository method, so no \
             CsvSchema impl is emitted to decode rows against. Drop \
             --live-validation, or drop the owner column"
            } else {
                "this resource's index is not a repository list the CSV schema is \
             emitted for"
            };
        plan.warn(format!(
            "--import: no CSV import route generated for {plural} — {reason}. \
             `autumn_web::data::csv::import_csv` is still available for a hand-written \
             import route; see docs/guide/generators.md."
        ));
    }
    // `create` and `update` translate validator messages (#2227), but the CSV import report
    // cannot: its row handler runs per line with no request locale.
    if options_with_key.i18n && import_enabled && metadata.has_validator_rules() {
        plan.warn(
            "`--i18n` translates the inline `#[validate(...)]` messages on the create and \
             update forms, but the CSV import report keeps them in English — the row handler \
             runs per line, with no request locale to look a message up in. Write your own \
             import route if that report must be translated too."
                .to_owned(),
        );
    }
    // Trash view with restore/purge controls (#1332).
    let trash_enabled = options_with_key.model.soft_delete
        && !options_with_key.api
        && !options_with_key.live
        && !options_with_key.live_validation
        && !options_with_key.model.sharded
        && !owner_authorizes;
    // Move up / Move down buttons and `POST /{plural}/{id}/move_up`|`move_down` (#1358), on
    // the plain HTML index only. Other variants still get the repository's `move_*` methods.
    let reorder_enabled = fields.iter().any(|f| f.kind.is_position())
        && !options_with_key.api
        && !options_with_key.live
        && !options_with_key.live_validation
        && !options_with_key.model.sharded
        && !owner_authorizes;
    // Explain a gated-off Trash view: without it, soft-deleted rows cannot be seen or
    // recovered (#1332).
    if options_with_key.model.soft_delete && !trash_enabled {
        let reason = if options_with_key.api {
            "an --api scaffold renders no HTML views"
        } else if options_with_key.live || options_with_key.live_validation {
            "restoring a row goes through the repository's `restore`, not the \
             broadcasting `save`, so a --live list would never learn the row came back"
        } else if options_with_key.model.sharded {
            "`page_only_deleted` cannot fan out across shards, so a trash page \
             would silently show one shard's deletions"
        } else {
            "the index is owner-scoped and the repository has no owner-filtered \
             deleted-rows scope; listing deleted rows without one would show every \
             user's trash"
        };
        plan.warn(format!(
            "--soft-delete: no Trash view generated for {plural} — {reason}. \
             The repository still has restore/purge/only_deleted, so a hand-written \
             trash route can use them; see docs/guide/generators.md."
        ));
    }
    // The macro rejects `position(...)` with `sharded` (#1358), and without it `delete_many`
    // keeps its multi-row chunks (`delete_chunk_size` keys off `config.position`), which races
    // the migration's row-level compaction triggers. Refuse the combination.
    if fields.iter().any(|f| f.kind.is_position()) && options_with_key.model.sharded {
        return Err(GenerateError::Config(format!(
            "position field on --sharded {plural}: not supported. \
             #[repository(..., sharded)] rejects position(...) outright — a move only \
             reaches the pool/shard it happens to be given — and the migration's \
             row-level compaction triggers are not safe against a sharded repository's \
             bulk delete, which keeps its full-size chunks with no `position` metadata \
             to know it must not. Drop the position field, or drop --sharded."
        )));
    }
    // Same soft-delete-augmented fields as the migration, so the throwaway table matches it.
    let smoke_test_fields =
        augment_fields_for_soft_delete(&fields, options_with_key.model.soft_delete)?;
    let mut smoke_test = render_smoke_test(
        backend,
        &pascal_name,
        &plural,
        options_with_key.api,
        &smoke_test_fields,
        options_with_key.model.id_type,
        metadata.indexes(),
        metadata.defaults(),
        metadata.validations(),
        authorize_wiring,
        bulk_delete_enabled,
    );
    // CSV export test (#1315). Built from `fields`, which match the `CsvSchema`, not
    // `smoke_test_fields`, which add `deleted_at`. It is kept out of `render_smoke_test` so
    // the two `&[Field]` lists cannot be swapped silently.
    if export_enabled {
        smoke_test.push_str(&render_csv_export_smoke_test(&plural, &fields));
    }
    // The route-based tests below are emitted under the same gates as their routes.
    if import_enabled {
        smoke_test.push_str(&render_csv_import_smoke_test(&plural));
    }
    if trash_enabled {
        smoke_test.push_str(&render_trash_lifecycle_smoke_test(&pascal_name, &plural));
    }
    if let Some(n) = nesting.as_ref() {
        smoke_test.push_str(&render_nested_write_path_smoke_test(
            &pascal_name,
            &plural,
            n,
        ));
    }
    plan.create(
        project_root.join("tests").join(format!("{snake_name}.rs")),
        smoke_test,
    );

    let main_path = project_root.join("src").join("main.rs");
    let main_existing = std::fs::read_to_string(&main_path).map_err(|_| {
        GenerateError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("missing {}", main_path.display()),
        ))
    })?;
    // A `richtext` column renders the editor, whose wrapper owns an `hx-post` for the preview,
    // so it has no htmx inline validation (#1255). `render_routes_file` filters it out too.
    let validated_field_names: Vec<String> = if options_with_key.live_validation {
        metadata
            .validations()
            .keys()
            .filter(|name| {
                !fields.iter().any(|f| {
                    // A phone or color control has no htmx path (#3405).
                    &&f.name == name && (f.kind.is_rich_text() || f.constraints.widget.is_some())
                })
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    // The search box and route exist only on the non-live HTML index (#1319); the model,
    // repository and migration get `searchable` regardless.
    let search_enabled = !options_with_key.model.searchable.is_empty()
        && !options_with_key.live
        && !options_with_key.live_validation;
    // State-machine fields whose `transition_{field}` handler main.rs mounts (#1326).
    let sm_field_names: Vec<String> = if options_with_key.api {
        Vec::new()
    } else {
        fields
            .iter()
            .filter(|f| f.state_machine.is_some())
            .map(|f| f.name.clone())
            .collect()
    };
    // `POST /{plural}/preview/{field}` handlers for each `richtext` column (#1255). From
    // `form_fields`: a `--default`ed column is not in the form, so it has no handler.
    let rich_text_field_names: Vec<String> = if options_with_key.api {
        Vec::new()
    } else {
        rich_text_fields(&form_fields)
            .iter()
            .map(|f| f.name.clone())
            .collect()
    };
    let routes = if options_with_key.api {
        ResourceRoutes::Api {
            live: options_with_key.live,
        }
    } else {
        ResourceRoutes::Html(HtmlRoutes {
            live: options_with_key.live,
            search: search_enabled,
            bulk_delete: bulk_delete_enabled,
            export_csv: export_enabled,
            // On revert, claim these entries even if the flag was not repeated: main.rs still
            // mounts them, and leaving them after the routes module is gone breaks the build.
            // Removing an absent entry is a no-op. On generate the gate alone decides.
            import_csv: import_enabled || for_revert,
            trash: trash_enabled || for_revert,
            reorder: reorder_enabled || for_revert,
            // On revert, the on-disk markers claim the nested entries when `--belongs-to` was
            // not repeated. Only on revert: on generate, `nesting` already folds in the
            // markers, and stale markers must not mount handlers the fresh module does not
            // emit.
            nested: nesting.is_some() || (for_revert && !nested_parents.is_empty()),
            validated_field_names: &validated_field_names,
            sm_field_names: &sm_field_names,
            rich_text_field_names: &rich_text_field_names,
        })
    };
    let route_entries = main_route_entries(&plural, &snake_name, &routes);
    let mut mods = vec!["models", "schema", "repositories"];
    if !options_with_key.api {
        mods.push("routes");
    }
    if policy_on {
        mods.push("policies");
    }
    let updated = update_main_rs(&main_existing, &mods, &route_entries);
    // `update_main_rs` only adds entries. A `--force` re-run without `--soft-delete` would
    // leave the trash entries mounting handlers the fresh routes module no longer defines,
    // and the project would not compile, so prune them.
    let updated = if trash_enabled {
        updated
    } else {
        crate::generate::schema_edit::remove_routes_entries(
            &updated,
            &[
                format!("routes::{plural}::trash"),
                format!("routes::{plural}::restore"),
                format!("routes::{plural}::purge"),
            ],
        )
    };
    // Issue #1393: the same for the CSV import pair. Besides a dropped `--import`, the
    // variant gates (`--sharded`, an `#[encrypted]` column) can turn the surface off.
    let updated = if import_enabled {
        updated
    } else {
        crate::generate::schema_edit::remove_routes_entries(
            &updated,
            &[
                format!("routes::{plural}::import_form"),
                format!("routes::{plural}::import"),
            ],
        )
    };
    // Folded into `updated` so main.rs gets a single `Modify` action (issue #1125).
    let updated = if policy_on {
        crate::generate::schema_edit::add_policy_registration_to_app(
            &updated,
            &format!("crate::models::{snake_name}::{pascal_name}"),
            &pascal_name,
            &snake_name,
        )
    } else {
        updated
    };
    // Issue #1349: without `.i18n_auto()` the generated `t!` lookups echo their keys.
    // Idempotent, and a no-op when the project installs its own bundle with `.i18n(...)`.
    //
    // No matching `Revert`: every `--i18n` resource shares this wiring, and removing it
    // while a sibling still calls `t!` would leave that sibling rendering raw keys.
    let updated = if options_with_key.i18n && !options_with_key.api {
        // Re-read so the warnings name the path the keys were actually written to.
        let (locale, dir) =
            scaffold_i18n::configured_i18n(&read_or_empty(&project_root.join("autumn.toml")));
        let i18n_dir_for_embed = dir.unwrap_or_else(|| "i18n".to_owned());
        let ftl_display_path = format!(
            "{i18n_dir_for_embed}/{}.ftl",
            locale.unwrap_or_else(|| "en".to_owned())
        );
        match scaffold_i18n::ensure_i18n_auto(&updated) {
            // Also embed the bundle for `--embed` builds, as `autumn new --with-i18n` does.
            scaffold_i18n::I18nAutoWiring::Wired(wired) => {
                scaffold_i18n::ensure_embedded_locales(&wired, &i18n_dir_for_embed).unwrap_or_else(
                    || {
                        plan.warn(format!(
                            "`main.rs` has no `embed_static!`/`embedded_static` anchors, so the                              `{i18n_dir_for_embed}/` bundle was NOT embedded — `.i18n_auto()`                              loads it from disk instead. That is fine for an ordinary build; an                              `autumn build --embed` binary, though, will carry no locales and                              PANICS at startup wherever `{i18n_dir_for_embed}/` is missing. Add                              `embed_locales!` and `.embedded_locales(&…)` by hand if you ship                              `--embed` builds."
                        ));
                        wired
                    },
                )
            }
            // Replacing the app's own (embedded or TMS-backed) bundle with a disk load is too
            // big a change for a generator, so only warn.
            scaffold_i18n::I18nAutoWiring::CustomBundle => {
                plan.warn(format!(
                    "src/main.rs installs its own translation bundle with `.i18n(...)`, which \
                     takes precedence over loading `{ftl_display_path}` from disk. The keys this scaffold just \
                     wrote there will NOT reach that bundle — add them to whatever source it is \
                     built from, or switch to `.i18n_auto()` to load from the filesystem."
                ));
                updated
            }
            // Inserting the call anywhere else could land it inside a comment, where it never
            // runs, so leave `main.rs` alone and warn.
            scaffold_i18n::I18nAutoWiring::NoAnchor => {
                plan.warn(
                    "src/main.rs has no `.routes(...)` call to anchor on, so `.i18n_auto()` was \
                     not wired in. Add it to your `autumn_web::app()` builder chain by hand — \
                     without it the generated `t!(locale, ...)` lookups render their KEYS \
                     instead of the English in i18n/en.ftl.",
                );
                updated
            }
        }
    } else {
        updated
    };
    plan.modify(main_path.clone(), updated);
    // The `mod` declarations are shared, so they are not reverted here:
    // `emit::sync_main_rs_mod_declarations` removes one once its module is gone from disk.
    plan.push_revert(Revert::RoutesEntries {
        path: main_path.clone(),
        entries: route_entries,
    });
    if policy_on {
        plan.push_revert(Revert::PolicyRegistration {
            path: main_path,
            pascal: pascal_name.clone(),
            snake: snake_name.clone(),
        });
    }

    // Each Cargo.toml edit is rendered against the on-disk file, so a second one would
    // clobber the model's. Drop the staged edits and plan the combined deps in one call.
    plan.actions.retain(|a| !a.path().ends_with("Cargo.toml"));
    let mut combined: Vec<(&str, &str)> = crate::generate::model::model_deps(backend)
        .iter()
        .copied()
        .chain(SCAFFOLD_EXTRA_DEPS.iter().copied())
        .collect();
    // The generated `{Pascal}Form` always derives `validator::Validate` (issue #1124).
    if !options_with_key.api || metadata.has_validator_rules() {
        combined.push((
            "validator",
            "{ version = \"0.21\", features = [\"derive\"] }",
        ));
    }
    // No missing-feature check here: `plan_model_with_options` already warned for
    // `rust_decimal` against the same Cargo.toml.
    if fields.iter().any(|f| f.kind.is_decimal()) {
        combined.push((
            "rust_decimal",
            match backend {
                DatabaseBackend::Postgres => {
                    "{ version = \"1\", features = [\"db-diesel2-postgres\", \"serde\"] }"
                }
                DatabaseBackend::Sqlite => "{ version = \"1\", features = [\"serde\"] }",
            },
        ));
    }
    plan_cargo_deps(
        &mut plan,
        project_root,
        &combined,
        &project_root.join("src/models"),
    );

    // The `retain` above dropped the `sqlite` feature `plan_model` added (issue #1924).
    if backend == DatabaseBackend::Sqlite {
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
        let updated = ensure_autumn_web_feature(&base, "sqlite");
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        // Pushed unconditionally — see `plan_cargo_deps`'s matching comment.
        plan.push_revert(Revert::CargoAutumnWebFeature {
            path: cargo_path,
            feature: "sqlite".to_owned(),
            owner_dir: Some(project_root.join("src/models")),
        });
    }

    // The HTML routes render through `autumn_web::form::*`, gated on `maud` (issue #1124).
    if !options_with_key.api {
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
        let updated = ensure_autumn_web_feature(&base, "maud");
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        // Pushed unconditionally: at `destroy` time the plan is recomputed against the
        // generated Cargo.toml, where "maud" is already present, so `updated == base`.
        plan.push_revert(Revert::CargoAutumnWebFeature {
            path: cargo_path,
            feature: "maud".to_owned(),
            owner_dir: Some(project_root.join("src").join("routes")),
        });
    }

    // #1349: `t!`, the `Locale` extractor and `.i18n_auto()` are gated on `i18n`. No
    // `Revert`: the `.i18n_auto()` call above is never taken back out, so removing the
    // feature under it would break the build.
    if options_with_key.i18n && !options_with_key.api {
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
        let updated = ensure_autumn_web_feature(&base, "i18n");
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path, updated);
        }
    }

    // Issue #1315: the `CsvSchema` impl and `export.csv` handler need the off-by-default
    // `csv` feature.
    if export_enabled {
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
        let updated = ensure_autumn_web_feature(&base, "csv");
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        // Pushed unconditionally, as for `maud`. `owner_dir: None`: a surviving `--live` or
        // `--sharded` routes module does not use `csv`, so the `autumn_web::data::csv::`
        // marker in `emit::autumn_web_feature_markers` decides instead.
        plan.push_revert(Revert::CargoAutumnWebFeature {
            path: cargo_path,
            feature: "csv".to_owned(),
            owner_dir: None,
        });
    }

    // #1393: the import handler takes a `Multipart` body, gated on the off-by-default
    // `multipart` feature. Its `csv` need is covered above: import requires export.
    //
    // Claimed on destroy even when `--import` is not repeated: unlike `export_enabled`,
    // which follows the model's shape, the flag does not survive a bare `destroy scaffold`.
    // The revert is a no-op when the feature is absent.
    if import_enabled || for_revert {
        let cargo_path = project_root.join("Cargo.toml");
        if import_enabled {
            let base = plan
                .actions
                .iter()
                .rev()
                .find_map(|a| match a {
                    Action::Modify { path, contents } if path == &cargo_path => {
                        Some(contents.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| read_or_empty(&cargo_path));
            let updated = ensure_autumn_web_feature(&base, "multipart");
            if updated != base {
                plan.actions.retain(|a| a.path() != cargo_path);
                plan.modify(cargo_path.clone(), updated);
            }
        }
        // `owner_dir: None`, as for `csv`: the `Multipart` marker in
        // `emit::autumn_web_feature_markers` decides.
        plan.push_revert(Revert::CargoAutumnWebFeature {
            path: cargo_path,
            feature: "multipart".to_owned(),
            owner_dir: None,
        });
    }

    // Issue #1319: a searchable index inlines an htmx `<script>` and its results handler
    // extracts `HxRequest`, both gated on `htmx`.
    if search_enabled && !options_with_key.api {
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
        let updated = ensure_autumn_web_feature(&base, "htmx");
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        plan.push_revert(Revert::CargoAutumnWebFeature {
            path: cargo_path,
            feature: "htmx".to_owned(),
            owner_dir: Some(project_root.join("src").join("routes")),
        });
    }

    // Issue #3408: a project with `default-features = false` needs each widget family the
    // routes render: `bulk_actions_form` and `transition_controls` (`widgets-workflow`),
    // `active_search_input` (`widgets-search`).
    let workflow_widgets = bulk_delete_enabled || !sm_field_names.is_empty();
    let search_widgets = search_enabled && !options_with_key.api;
    for (feature, needed) in [
        ("widgets-workflow", workflow_widgets),
        ("widgets-search", search_widgets),
    ] {
        if !needed {
            continue;
        }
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
            plan.modify(cargo_path.clone(), updated);
        }
        // `owner_dir: None`: the markers in `emit::autumn_web_feature_markers` decide.
        plan.push_revert(Revert::CargoAutumnWebFeature {
            path: cargo_path,
            feature: feature.to_owned(),
            owner_dir: None,
        });
    }

    // #1236: attachment fields need `storage` (the `Blob` column and blob store) and
    // `multipart` (the create and update handlers take a `Multipart` body).
    //
    // Blob keys are `{plural}/{field}/{nanos}_{uuid}`; the `Uuid::new_v4()` suffix keeps two
    // uploads with the same timestamp apart, so `uuid` needs `v4`. `plan_cargo_deps`'s
    // `CargoDeps` revert removes the whole `uuid` dep at destroy time.
    if has_attachment_fields(&fields) {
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
        let feats: &[&str] = &["storage", "multipart"];
        let mut updated = base.clone();
        for feat in feats {
            updated = ensure_autumn_web_feature(&updated, feat);
        }
        updated = ensure_dependency_feature(&updated, "uuid", "v4");
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        // Pushed unconditionally, as for `maud`: at `destroy` time `updated == base`.
        let models_dir = project_root.join("src").join("models");
        for feat in feats {
            plan.push_revert(Revert::CargoAutumnWebFeature {
                path: cargo_path.clone(),
                feature: (*feat).to_owned(),
                owner_dir: Some(models_dir.clone()),
            });
        }

        // `StorageConfig::backend` defaults to `Disabled`, so without a `[storage]` block the
        // first upload answers 500. The backend is the operator's choice, so warn instead of
        // writing one.
        let autumn_toml = project_root.join("autumn.toml");
        let toml_contents = plan
            .actions
            .iter()
            .rev()
            .find_map(|a| match a {
                Action::Modify { path, contents } if path == &autumn_toml => Some(contents.clone()),
                _ => None,
            })
            .unwrap_or_else(|| read_or_empty(&autumn_toml));
        if !toml_contents.contains("[storage]") {
            plan.warnings.push(
                "attachment columns need a storage backend: `autumn.toml` has no `[storage]` \
                 section, so uploads will fail with 500 \"storage not configured\". Add:\n\
                 \n    [storage]\n    backend = \"local\"\n\n    [storage.local]\n    \
                 root = \"target/blobs\"\n    mount_path = \"/_blobs\"\n\n\
                 for development (see docs/guide/storage.md for S3 in production)."
                    .to_owned(),
            );
        }
    }

    // #1255: the show view, preview route and form control call
    // `autumn_web::markdown::render_user_content`, gated on `markdown`. `--api` renders
    // neither, so it needs no feature. The show view renders every richtext column, including
    // a `--default`ed one the form drops, so this reads `fields`; the preview routes exist
    // only for form columns, so their exemption below reads `rich_text_field_names`.
    let rich_text_views = has_rich_text_fields(&fields) && !options_with_key.api;
    if rich_text_views {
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
        let updated = ensure_autumn_web_feature(&base, "markdown");
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        // Pushed unconditionally, as for `maud`.
        plan.push_revert(Revert::CargoAutumnWebFeature {
            path: cargo_path,
            feature: "markdown".to_owned(),
            owner_dir: Some(project_root.join("src").join("routes")),
        });
    }

    // --live requires `ws` (sse::stream), `maud` (LiveFragment/Markup), and `htmx`.
    // --live-validation alone also emits Markup-returning validate handlers and
    // references HTMX_JS_PATH, so it requires `htmx` + `maud` even without `ws`.
    if options_with_key.live || options_with_key.live_validation {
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
        let mut updated = base.clone();
        let feats: &[&str] = if options.live {
            &["htmx", "maud", "ws"]
        } else {
            &["htmx", "maud"]
        };
        for feat in feats {
            updated = ensure_autumn_web_feature(&updated, feat);
        }
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        // Pushed unconditionally — see `plan_cargo_deps`'s matching comment.
        let routes_dir = project_root.join("src").join("routes");
        for feat in feats {
            plan.push_revert(Revert::CargoAutumnWebFeature {
                path: cargo_path.clone(),
                feature: (*feat).to_owned(),
                owner_dir: Some(routes_dir.clone()),
            });
        }
    }

    // The smoke test uses `autumn_web::test::TestDb`, gated on `test-support`. It goes in
    // `[dev-dependencies]` so release builds do not pull in `testcontainers`.
    {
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
        let updated = ensure_dev_dependency_test_support(&base, env!("CARGO_PKG_VERSION"));
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path.clone(), updated);
        }
        // Pushed unconditionally. `owner_dir` is `src/models`: every scaffold gets the smoke
        // test, including `--api` ones with no routes file.
        plan.push_revert(Revert::CargoAutumnWebDevFeature {
            path: cargo_path,
            feature: "test-support".to_owned(),
            owner_dir: Some(project_root.join("src").join("models")),
        });
    }

    // `#[tokio::test]` needs tokio's `rt` and `macros`. `autumn new` projects have them, but
    // a hand-written Cargo.toml may not, and `#[ignore]`d tests still compile.
    {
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
        let updated = ensure_dev_dependency_tokio_test_features(&base);
        if updated != base {
            plan.actions.retain(|a| a.path() != cargo_path);
            plan.modify(cargo_path, updated);
        }
    }

    // ── autumn.toml: exempt the form-echoing POST routes from the submit-token guard.
    //
    // `POST /{plural}/validate/{field}` (#1360) and `POST /{plural}/preview/{field}` (#1255)
    // `hx-include` the whole form, so a helper request would consume the one-time
    // `_submit_token` and the real submit would replay instead of mutating. The markup's
    // `hx-params="not _submit_token"` covers only the default field name; the prefix
    // exemption covers any `security.submit_token.field_name`.
    let mut exempt_segments: Vec<&str> = Vec::new();
    if options_with_key.live_validation {
        exempt_segments.push("validate");
    }
    if !rich_text_field_names.is_empty() {
        exempt_segments.push("preview");
    }
    if !exempt_segments.is_empty() {
        let autumn_toml_path = project_root.join("autumn.toml");
        if autumn_toml_path.exists() {
            for segment in exempt_segments {
                // Re-read the planned content so a second segment merges into the first.
                let toml_existing = plan
                    .actions
                    .iter()
                    .rev()
                    .find_map(|a| match a {
                        Action::Modify { path, contents } if path == &autumn_toml_path => {
                            Some(contents.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| read_or_empty(&autumn_toml_path));
                // `None` means the user already owns this exemption. Recording a revert then
                // would let `autumn destroy` delete an entry this scaffold never added.
                if let Some(updated_toml) =
                    append_submit_token_exempt_to_toml(&toml_existing, &plural, segment)
                {
                    plan.actions.retain(|a| a.path() != autumn_toml_path);
                    plan.modify(autumn_toml_path.clone(), updated_toml);
                    plan.push_revert(Revert::SubmitTokenValidateExempt {
                        path: autumn_toml_path.clone(),
                        plural: plural.clone(),
                        segment: segment.to_owned(),
                    });
                }
            }
        }
    }

    // Issue #2328: when a run drops a flag, the scaffold no longer emits that code.
    // Remove the feature that the code needed. `destroy` uses its own reverts.
    // Keep `i18n` and `maud`. `.i18n_auto()` and the shared layout use them.
    // Only a feature that the files this run overwrites used before is released.
    // A first run, a hand-made model, or a controller keeps every feature.
    let released_routes_dir = project_root.join("src").join("routes");
    let released_own_routes = released_routes_dir.join(format!("{plural}.rs"));
    if !for_revert {
        let cargo_path = project_root.join("Cargo.toml");
        let attachments = has_attachment_fields(&fields);
        let htmx_needed = (search_enabled && !options_with_key.api)
            || options_with_key.live
            || options_with_key.live_validation;
        // Only `htmx` has no source marker, so only it names an owner.
        let htmx_owner = Some((released_routes_dir, released_own_routes));
        let released = [
            ("csv", !export_enabled, None),
            ("multipart", !import_enabled && !attachments, None),
            ("storage", !attachments, None),
            ("markdown", !rich_text_views, None),
            ("ws", !options_with_key.live, None),
            ("htmx", !htmx_needed, htmx_owner),
            ("widgets-workflow", !workflow_widgets, None),
            ("widgets-search", !search_widgets, None),
        ];
        for (feature, unused, owner) in released {
            if unused {
                plan.release_feature(cargo_path.clone(), feature, owner);
            }
        }
        plan.settle_released_features();
    }

    Ok(plan)
}

/// Fixed, unconditional (non-`--live`, non-attachment-gated) names the
/// generated `src/routes/<plural>.rs` file imports for every non-`--api`
/// scaffold — see the `use` block at the top of [`render_routes_file`]'s
/// template. An enum field whose generated type name (`pascal(field)`)
/// matches one of these produces a second, conflicting `use` of the same
/// name (`use crate::models::…::{…, Path}` alongside
/// `use autumn_web::extract::Path;`), which fails with E0252 before the
/// scaffold can compile — confirmed by generating `path:enum{a,b}`.
///
/// Lowercase framework imports (`get`, `html`, `post`, `secured`,
/// `pagination_nav`) can never collide: `pascal()` always capitalizes the
/// first letter, so a `snake_case` field name can't produce a lowercase type
/// name.
pub(super) const ROUTES_FILE_RESERVED_NAMES: &[&str] = &[
    "Path",
    "Page",
    "PageRequest",
    "Bytes",
    "CsrfFormField",
    "CsrfToken",
    "SubmitFormField",
    "SubmitToken",
    "PagerOptions",
    "Flash",
    "ShardedDb",
    "Db",
    "AutumnError",
    "AutumnResult",
    "Markup",
    "RunQueryDsl",
    "ToString",
    "Changeset",
    "IntoChangeset",
];

/// Reject an `enum{…}` field whose generated type name collides with one of
/// [`ROUTES_FILE_RESERVED_NAMES`], or with the scaffold's own generated
/// `{pascal_name}Form` changeset struct (`render_model_form`). Only relevant
/// when `generate scaffold` will actually emit `src/routes/<plural>.rs`
/// (i.e. not `--api`, which skips that file entirely).
pub(super) fn validate_enum_field_names_against_routes_imports(
    fields: &[Field],
    pascal_name: &str,
) -> Result<(), GenerateError> {
    let form_ty = format!("{pascal_name}Form");
    for f in fields {
        let Some(enum_ty) = f.enum_type_name() else {
            continue;
        };
        if ROUTES_FILE_RESERVED_NAMES.contains(&enum_ty.as_str()) {
            return Err(GenerateError::InvalidField {
                token: format!("{}:enum{{...}}", f.name),
                reason: format!(
                    "the generated enum type '{enum_ty}' collides with a name the scaffold's \
                     routes file always imports; rename the field"
                ),
            });
        }
        if enum_ty == form_ty {
            return Err(GenerateError::InvalidField {
                token: format!("{}:enum{{...}}", f.name),
                reason: format!(
                    "the generated enum type '{enum_ty}' collides with the scaffold's own \
                     generated '{form_ty}' changeset form struct; rename the field"
                ),
            });
        }
    }
    Ok(())
}

/// `for_revert` skips the generation-only refusals: `autumn destroy scaffold`
/// recomputes the plan it is about to revert, and refusing there would strand
/// the very files the user asked to delete (same posture as the `slug`/
/// `lock_version` gates in `plan_scaffold_with_options_impl`).
pub(super) fn parse_query_specs(
    fields: &[Field],
    queries: &[String],
    for_revert: bool,
    // The lookup argument's Rust type must match the model field's, which
    // differs for `Uuid`/`Decimal` on SQLite (issue #1924).
    backend: DatabaseBackend,
) -> Result<Vec<QuerySpec>, GenerateError> {
    let mut parsed = Vec::with_capacity(queries.len());
    for query in queries {
        let (method, field_name) =
            query
                .split_once(':')
                .ok_or_else(|| GenerateError::InvalidField {
                    token: query.clone(),
                    reason: "expected `method:field`, for example `find_by_tag:tag`".into(),
                })?;
        let method = method.trim();
        let field_name = field_name.trim();
        if !method.starts_with("find_by_") || !is_valid_fn_name(method) {
            return Err(GenerateError::InvalidField {
                token: query.clone(),
                reason: "query method must be a valid `find_by_<field>` function name".into(),
            });
        }
        let method_field = method
            .strip_prefix("find_by_")
            .expect("prefix checked above");
        let field =
            field_by_name(fields, field_name).ok_or_else(|| GenerateError::InvalidField {
                token: query.clone(),
                reason: format!("unknown field '{field_name}'"),
            })?;
        if method_field != field_name {
            return Err(GenerateError::InvalidField {
                token: query.clone(),
                reason: format!(
                    "query method suffix '{method_field}' must match field '{field_name}'"
                ),
            });
        }
        if field.is_enum() {
            // The repository file imports only the model and its New/Update companions, so a
            // parameter of the field's enum type would not resolve.
            return Err(GenerateError::InvalidField {
                token: query.clone(),
                reason: format!("`--query` on enum field '{field_name}' is not yet supported"),
            });
        }
        // Issue #1340: on a randomized encrypted column a fresh nonce per write means an
        // equality lookup never matches; it compiles, then fails at runtime with
        // `EncryptionError::RandomizedEqualityLookup`.
        if !for_revert && field.is_randomized_encrypted() {
            return Err(GenerateError::InvalidField {
                token: query.clone(),
                reason: randomized_equality_lookup_reason(
                    field_name,
                    "has a `--query` derived equality lookup",
                ),
            });
        }
        if parsed.iter().any(|spec: &QuerySpec| spec.method == method) {
            return Err(GenerateError::InvalidField {
                token: query.clone(),
                reason: format!("duplicate query method '{method}'"),
            });
        }
        parsed.push(QuerySpec {
            method: method.to_owned(),
            field_name: field_name.to_owned(),
            rust_type: field.rust_type_for(backend),
        });
    }
    // Every `unique` field gets a `find_by_<field>` lookup without `--query` (issue #1032).
    // Enum fields are skipped for the import limitation `--query` rejects above.
    for field in fields {
        if field.unique
            && !field.is_enum()
            && !parsed.iter().any(|spec| spec.field_name == field.name)
        {
            parsed.push(QuerySpec {
                method: format!("find_by_{}", field.name),
                field_name: field.name.clone(),
                rust_type: field.rust_type_for(backend),
            });
        }
    }
    Ok(parsed)
}

pub(super) fn is_valid_fn_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first == '_')
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// Resolve the sharding key field from options and field list.
///
/// Returns `None` when sharding is not enabled. When sharding is enabled,
/// returns the explicitly requested key (validated against model fields and
/// `id`), or falls back to `tenant_id` if present, then `id`.
pub(super) fn resolve_shard_key(
    fields: &[Field],
    options: &ModelOptions,
) -> Result<Option<String>, GenerateError> {
    if !options.sharded {
        return Ok(None);
    }
    if let Some(ref key) = options.shard_key {
        let valid = key == "id" || field_by_name(fields, key).is_some();
        if !valid {
            return Err(GenerateError::InvalidField {
                token: key.clone(),
                reason: format!(
                    "shard_key field `{key}` does not exist on this model; \
                     pass an existing field name or `id`"
                ),
            });
        }
        return Ok(Some(key.clone()));
    }
    if field_by_name(fields, "tenant_id").is_some() {
        return Ok(Some("tenant_id".to_owned()));
    }
    Ok(Some("id".to_owned()))
}
