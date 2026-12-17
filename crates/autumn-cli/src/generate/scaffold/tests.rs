use std::collections::{BTreeMap, BTreeSet};

use autumn_web::config::DatabaseBackend;

use super::columns::{kind_is_sortable, validator_code_for_rule};
use super::csv::{
    BYTEA_HEX_FROM_FN, BYTEA_HEX_TO_FN, csv_kind_is_text, csv_value_expr, render_csv_schema_impl,
};
use super::main_rs::{
    append_submit_token_exempt_to_toml, remove_submit_token_exempt_from_toml,
    submit_token_exempt_prefix,
};
use super::plan::resolve_shard_key;
use super::repository::render_repository_file;
use super::smoke::render_reference_stub_tables_sql;
use super::smoke_data::{
    enum_rejection_insert_sql, sql_sample_literal, sql_seed_value_expr, unique_sample_literal,
    unique_sample_literal_variant,
};
use super::views::decimal_literal_at_scale;
use crate::generate::dsl::{Field, FieldKind, IdType, parse_fields};
use crate::generate::emit::{Action, Revert};

use super::*;
use crate::generate::Flags;
use crate::generate::dsl::FieldConstraints;
use std::fs;
use tempfile::TempDir;

fn project_with_main(template: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/main.rs"), template).unwrap();
    tmp
}

/// Write a minimal existing `src/models/<base>.rs` (i64-keyed) so a
/// `references` column targeting it counts as present — both for
/// `check_reference_targets`' warning and for the scaffold's
/// references→select promotion (issue #1135 AC 2), which needs the
/// target's schema entry to exist.
fn write_target_model(tmp: &TempDir, base: &str, pascal: &str) {
    fs::create_dir_all(tmp.path().join("src/models")).unwrap();
    fs::write(
        tmp.path().join(format!("src/models/{base}.rs")),
        format!("#[autumn_web::model]\npub struct {pascal} {{\n    #[id]\n    pub id: i64,\n}}\n"),
    )
    .unwrap();
}

fn default_main() -> &'static str {
    r#"use autumn_web::prelude::*;

pub fn layout(title: &str, current_path: &str, flash: maud::Markup, content: maud::Markup) -> maud::Markup {
    let _ = (current_path, flash);
    maud::html! {
        title { (title) }
        (content)
    }
}

#[get("/")]
async fn index() -> &'static str { "ok" }

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(routes![index])
        .run()
        .await;
}
"#
}

/// A `src/main.rs` with no shared `pub fn layout` — used to exercise the
/// actionable error the scaffold generator raises when the target app has
/// no shared layout for the HTML views to render through (issue #1130).
fn main_without_layout() -> &'static str {
    r#"use autumn_web::prelude::*;

#[get("/")]
async fn index() -> &'static str { "ok" }

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(routes![index])
        .run()
        .await;
}
"#
}

/// Issue #1384: `generate scaffold` refuses a `{translatable}` column
/// rather than emit a CRUD form whose single text input would replace the
/// whole per-locale container on first save.
#[test]
fn plan_rejects_a_translatable_field_and_points_at_generate_model() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String{translatable}".into(), "body:Text".into()],
        "20260427000000",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("translatable"), "{err}");
    assert!(err.contains("generate model"), "{err}");
    assert!(err.contains("title"), "{err}");
}

/// The refusal is narrow: a scaffold with no translatable column is
/// unaffected (issue #1384 AC7).
#[test]
fn plan_still_accepts_a_scaffold_without_translatable_fields() {
    let tmp = project_with_main(default_main());
    assert!(
        plan_scaffold(
            tmp.path(),
            "Post",
            &["title:String".into(), "body:Text".into()],
            "20260427000000",
        )
        .is_ok()
    );
}

#[test]
fn plan_creates_full_scaffold() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "body:Text".into(),
            "published:bool".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let paths: Vec<String> = plan
        .actions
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
        .collect();
    for expected in [
        "src/models/post.rs",
        "src/models/mod.rs",
        "migrations/20260427000000_create_posts/up.sql",
        "migrations/20260427000000_create_posts/down.sql",
        "src/schema.rs",
        "src/repositories/post.rs",
        "src/repositories/mod.rs",
        "src/routes/posts.rs",
        "src/routes/mod.rs",
        "tests/post.rs",
        "src/main.rs",
    ] {
        assert!(
            paths.iter().any(|p| p == expected),
            "missing expected action for {expected}; got {paths:?}"
        );
    }
}

#[test]
fn generate_then_destroy_scaffold_round_trips_to_original_project_state() {
    temp_env::with_vars(
        [
            ("AUTUMN_DATABASE__PRIMARY_URL", None::<&str>),
            ("AUTUMN_DATABASE__URL", None::<&str>),
            ("DATABASE_URL", None::<&str>),
        ],
        || {
            let tmp = project_with_main(default_main());
            // The dependencies `autumn new` ships (`templates/Cargo.toml.tmpl`).
            let cargo_path = tmp.path().join("Cargo.toml");
            fs::write(
                &cargo_path,
                "[package]\nname = \"x\"\n\n\
                     [dependencies]\n\
                     autumn-web = \"0.6.0\"\n\
                     maud = { version = \"0.27\", features = [\"axum\"] }\n\
                     diesel_migrations = \"2\"\n\n\
                     [dev-dependencies]\n\
                     tokio = { version = \"1\", features = [\"rt\", \"macros\"] }\n",
            )
            .unwrap();
            let main_path = tmp.path().join("src/main.rs");
            let original_cargo = fs::read_to_string(&cargo_path).unwrap();
            let original_main = fs::read_to_string(&main_path).unwrap();

            let plan = plan_scaffold(
                tmp.path(),
                "Post",
                &["title:String".into()],
                "20260427000000",
            )
            .unwrap();
            plan.execute(Flags::default()).unwrap();
            assert!(tmp.path().join("src/models/post.rs").exists());
            assert!(tmp.path().join("src/routes/posts.rs").exists());

            let destroy_plan = plan_scaffold(
                tmp.path(),
                "Post",
                &["title:String".into()],
                "99999999999999",
            )
            .unwrap();
            destroy_plan.revert(Flags::default()).unwrap();

            for gone in [
                "src/models/post.rs",
                "src/models/mod.rs",
                "src/schema.rs",
                "src/repositories/post.rs",
                "src/repositories/mod.rs",
                "src/routes/posts.rs",
                "src/routes/mod.rs",
                "tests/post.rs",
            ] {
                assert!(!tmp.path().join(gone).exists(), "{gone} should be removed");
            }
            assert!(
                fs::read_dir(tmp.path().join("migrations"))
                    .map_or(true, |mut d| d.next().is_none()),
                "migration directory must be removed"
            );
            assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
            assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
        },
    );
}

#[test]
fn plan_errors_when_main_rs_missing() {
    // A missing `src/main.rs` gets the same Config error as a layout-less one, pointing
    // at `autumn new` / `--api`. Other io errors stay `GenerateError::Io`.
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
    let err = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap_err();
    match err {
        GenerateError::Config(msg) => {
            assert!(
                msg.contains("pub fn layout") && msg.contains("autumn new"),
                "missing main.rs must yield the actionable shared-layout error: {msg}"
            );
        }
        other => panic!("expected an actionable Config error, got: {other:?}"),
    }
}

#[test]
fn execute_writes_form_for_helper_with_formmodel_delegation() {
    // #1135: controls come from the `#[model]`-derived `FormModel` descriptors, and the
    // whole form renders through one shared `form_for` helper.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("impl autumn_web::form::FormModel for PostForm"),
        "PostForm must implement FormModel: {routes}"
    );
    assert!(
        routes.contains("<Post as autumn_web::form::FormModel>::form_fields()"),
        "PostForm must delegate its descriptors to the derived model impl: {routes}"
    );
    assert!(routes.contains("fn post_form_for("), "{routes}");
    assert!(
        routes.contains("autumn_web::form::form_for(changeset, action, \"post\")"),
        "the shared helper must render through form_for: {routes}"
    );
    assert!(
        !routes.contains("autumn_web::form::required_text_input(&changeset"),
        "no per-field input helpers may remain in the views: {routes}"
    );
}

#[test]
fn execute_references_column_renders_select_with_loaded_options() {
    // #1135: the derive sees a plain `i64`; the scaffold overrides it with a `Select` of
    // the referenced ids, loaded by every handler that renders the form. The target
    // model exists here, so the promotion applies.
    let tmp = project_with_main(default_main());
    write_target_model(&tmp, "post", "Post");
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/comments.rs")).unwrap();
    assert!(
        routes.contains("post_id_options: &[(String, String)],"),
        "helper must take the reference options: {routes}"
    );
    assert!(
        routes.contains(
            "let mut post_id_select = vec![(String::new(), \"— Select —\".to_string())];"
        ),
        "non-nullable reference must get a blank 'please select' placeholder: {routes}"
    );
    assert!(
            routes.contains(
                ".override_field(\"post_id\", autumn_web::form::FieldControl::Select { options: post_id_select })"
            ),
            "reference column must be promoted to a Select: {routes}"
        );
    assert!(
        routes.contains(
            "async fn post_id_select_options(db: &mut Db) -> AutumnResult<Vec<(String, String)>>"
        ),
        "must emit an options loader: {routes}"
    );
    assert!(
        routes.contains("posts::table") && routes.contains(".select(posts::id)"),
        "loader must query the referenced table's ids: {routes}"
    );
    assert!(
        routes.contains("use crate::schema::{comments, posts};"),
        "referenced table's schema module must be imported: {routes}"
    );
    assert_eq!(
        routes
            .matches("let post_id_options = post_id_select_options(&mut db).await?;")
            .count(),
        4,
        "new_form, edit_form, create 422, and update 422 must all load options: {routes}"
    );
    assert!(
        routes.contains("pub async fn new_form(\n    mut db: Db,"),
        "new_form must take a DB handle to load reference options: {routes}"
    );
    assert!(
        routes.contains(
            "csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref(), &post_id_options))"
        ),
        "view bodies must pass the loaded options to the helper: {routes}"
    );
}

#[test]
fn execute_nullable_references_column_gets_unset_placeholder() {
    let tmp = project_with_main(default_main());
    write_target_model(&tmp, "post", "Post");
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["post:Option<references>".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/comments.rs")).unwrap();
    assert!(
        routes
            .contains("let mut post_id_select = vec![(String::new(), \"— Unset —\".to_string())];"),
        "nullable reference must get an '— Unset —' placeholder: {routes}"
    );
}

#[test]
fn execute_references_column_with_missing_target_falls_back_to_number_input() {
    // A missing reference target is a warning, and the output must still compile. The
    // select needs the target's `src/schema.rs` entry, so with no `Post` model `post_id`
    // skips the whole select pipeline and keeps the derived number input.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/comments.rs")).unwrap();
    assert!(
        routes.contains("use crate::schema::comments;"),
        "only the resource's own schema module may be imported: {routes}"
    );
    assert!(
        !routes.contains("posts::"),
        "the missing target's schema module must never be referenced: {routes}"
    );
    assert!(
        !routes.contains("post_id_select_options"),
        "no options loader may be emitted for a missing target: {routes}"
    );
    assert!(
        !routes.contains(".override_field(\"post_id\""),
        "the column must keep the derived number input, not a Select: {routes}"
    );
    assert!(
        !routes.contains("post_id_options"),
        "the form helper must not take options for a missing target: {routes}"
    );
    assert!(
        !routes.contains("pub async fn new_form(\n    mut db: Db,"),
        "new_form must not gain a DB handle when no options are loaded: {routes}"
    );
}

#[test]
fn execute_mixed_reference_targets_keeps_select_only_for_present_target() {
    // `author` has a model and `post` does not: only `author` gets a select.
    let tmp = project_with_main(default_main());
    write_target_model(&tmp, "author", "Author");
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["author:references".into(), "post:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/comments.rs")).unwrap();
    assert!(
        routes.contains("use crate::schema::{comments, authors};")
            || routes.contains("use crate::schema::{authors, comments};"),
        "only the present target may join the schema import: {routes}"
    );
    assert!(
            routes.contains(
                ".override_field(\"author_id\", autumn_web::form::FieldControl::Select { options: author_id_select })"
            ),
            "the present target must keep its Select promotion: {routes}"
        );
    assert!(
        routes.contains("async fn author_id_select_options"),
        "the present target must keep its options loader: {routes}"
    );
    assert!(
        !routes.contains("posts::") && !routes.contains("post_id_select_options"),
        "the missing target must not produce select machinery: {routes}"
    );
    assert!(
        !routes.contains(".override_field(\"post_id\""),
        "the missing target's column must keep the derived number input: {routes}"
    );
}

#[test]
fn commentable_scaffold_hints_an_audit_clean_comment_router_mount() {
    // `autumn routes audit` cannot see into the comment router's `nest`. The hint must
    // pair it with the declaration that makes the mount enumerable, or the app fails
    // its own audit.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "comments:commentable".into()],
        "20260427000000",
    )
    .unwrap();
    let hint = plan
        .warnings
        .iter()
        .find(|w| w.contains("commentable::router"))
        .unwrap_or_else(|| panic!("no comment-router hint: {:?}", plan.warnings));
    assert!(
        hint.contains(
            ".declare_plugin_routes(autumn_web::commentable::route_infos(\"/comments\"))"
        ),
        "{hint}"
    );
}

#[test]
fn execute_self_referential_reference_keeps_select_without_target_model() {
    // A self-reference targets the table this command generates, so it is never missing
    // and keeps the select without a prior `src/models/category.rs`.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Category",
        &["name:String".into(), "category:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings.is_empty(),
        "a self-reference must not warn: {:?}",
        plan.warnings
    );
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/categories.rs")).unwrap();
    assert!(
            routes.contains(
                ".override_field(\"category_id\", autumn_web::form::FieldControl::Select { options: category_id_select })"
            ),
            "self-referential column must keep the Select promotion: {routes}"
        );
    assert!(
        routes.contains("async fn category_id_select_options"),
        "self-referential column must keep its options loader: {routes}"
    );
    assert!(
        routes.contains("use crate::schema::categories;"),
        "own table needs no extra schema import: {routes}"
    );
}

fn schema_org_options(ty: &str, map: &[&str]) -> ScaffoldOptions {
    ScaffoldOptions {
        schema_org: Some(ty.to_owned()),
        schema_org_map: map.iter().map(|s| (*s).to_owned()).collect(),
        ..Default::default()
    }
}

fn file_text(plan: &Plan, suffix: &str) -> String {
    plan.actions
        .iter()
        .find_map(|a| match a {
            Action::Create { path, contents } | Action::Modify { path, contents }
                if path.to_string_lossy().replace('\\', "/").ends_with(suffix) =>
            {
                Some(contents.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no planned file ending {suffix}"))
}

#[test]
fn schema_org_scaffold_with_no_fields_seeds_them_from_the_type() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Recipe",
        &[],
        "20261127000000",
        &schema_org_options("recipe", &[]),
    )
    .unwrap();
    let model = file_text(&plan, "src/models/recipe.rs");
    assert!(model.contains("pub name: String,"), "{model}");
    assert!(
        model.contains("pub recipe_ingredient: Option<String>,"),
        "{model}"
    );
    let routes = file_text(&plan, "src/routes/recipes.rs");
    assert!(
        routes.contains("fn json_ld(row: &Recipe) -> autumn_web::json_ld::JsonLd {"),
        "{routes}"
    );
    assert!(routes.contains("JsonLd::new(\"Recipe\")"), "{routes}");
    assert!(routes.contains(".set(\"image\", &row.image)"), "{routes}");
    assert!(
        routes.contains(
            ".set_opt(\"recipeIngredient\", row.recipe_ingredient.as_deref().map(json_ld_lines))"
        ),
        "{routes}"
    );
    assert!(
        routes.contains("fn json_ld_lines(text: &str) -> Vec<&str>"),
        "{routes}"
    );
    // The show view renders the block after the property list.
    let list_at = routes
        .find("(autumn_web::widgets::property_list(&props))\n        (json_ld(&row))")
        .expect("splice");
    assert!(
        list_at > routes.find("pub async fn show(").expect("show"),
        "{routes}"
    );
}

#[test]
fn schema_org_scaffold_binds_the_given_fields() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Mug",
        &[
            "name:String".into(),
            "cost:money".into(),
            "sku:String".into(),
            "notes:Text".into(),
        ],
        "20261127000000",
        &schema_org_options("Product", &["cost=offers.price"]),
    )
    .unwrap();
    let routes = file_text(&plan, "src/routes/mugs.rs");
    assert!(
        routes.contains("let offers = JsonLd::node(\"Offer\")\n        .set(\"price\", row.cost);"),
        "{routes}"
    );
    assert!(
        routes.contains(".set_opt(\"offers\", Some(offers).filter(JsonLd::has_properties))"),
        "{routes}"
    );
    assert!(routes.contains(".set(\"sku\", &row.sku)"), "{routes}");
    let json_ld_fn = &routes[routes.find("fn json_ld(").expect("fn")..];
    let json_ld_fn = &json_ld_fn[..json_ld_fn.find("\n}\n").expect("fn end")];
    assert!(!json_ld_fn.contains("row.notes"), "{json_ld_fn}");
    assert!(!routes.contains("json_ld_lines"), "{routes}");
}

#[test]
fn schema_org_reaches_the_state_machine_show_view() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Event",
        &[
            "name:String".into(),
            "start_date:Timestamp".into(),
            "status:String:states(draft->live)".into(),
        ],
        "20261127000000",
        &schema_org_options("Event", &[]),
    )
    .unwrap();
    let routes = file_text(&plan, "src/routes/events.rs");
    assert!(routes.contains("async fn show_view("), "{routes}");
    assert!(
        routes.contains("(autumn_web::widgets::property_list(&props))\n        (json_ld(row))"),
        "{routes}"
    );
}

#[test]
fn without_schema_org_the_routes_have_no_json_ld() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    let routes = file_text(&plan, "src/routes/posts.rs");
    assert!(!routes.contains("json_ld"), "{routes}");
}

#[test]
fn schema_org_refusals_name_the_problem() {
    let tmp = project_with_main(default_main());
    let err = |fields: &[&str], opts: ScaffoldOptions| {
        let fields: Vec<String> = fields.iter().map(|s| (*s).to_owned()).collect();
        plan_scaffold_with_options(tmp.path(), "Thing", &fields, "20261127000000", &opts)
            .map(|_| ())
            .expect_err("refused")
            .to_string()
    };
    let msg = err(
        &["name:String"],
        ScaffoldOptions {
            api: true,
            ..schema_org_options("Thing", &[])
        },
    );
    assert!(msg.contains("`--api` renders no views"), "{msg}");
    let msg = err(
        &["name:String"],
        ScaffoldOptions {
            schema_org_map: vec!["name=name".into()],
            ..Default::default()
        },
    );
    assert!(msg.contains("needs `--schema-org <Type>`"), "{msg}");
    let msg = err(&["colour:String"], schema_org_options("Thing", &[]));
    assert!(
        msg.contains("no column matches a `Thing` property"),
        "{msg}"
    );
    let msg = err(&[], schema_org_options("Thing", &[]));
    assert!(msg.contains("nothing to seed"), "{msg}");
    let msg = err(&["name:String"], schema_org_options("Thingy", &[]));
    assert!(msg.contains("Did you mean `Thing`"), "{msg}");
}

#[test]
fn execute_writes_a_routes_file_referencing_model() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    // Non-`--live` updates use a raw diesel column tuple, so `UpdatePost` would be an
    // unused import.
    assert!(routes.contains("use crate::models::post::{Post, NewPost};"));
    assert!(!routes.contains("UpdatePost"), "{routes}");
    assert!(routes.contains("#[get(\"/posts\")]"));
    assert!(routes.contains("#[get(\"/posts/{id}\")]"));
    assert!(
        !routes.contains("#[secured]\n#[get(\"/posts\")]"),
        "index should be reachable by the five-command scaffold smoke test"
    );
    assert!(
        !routes.contains("#[secured]\n#[get(\"/posts/{id}\")]"),
        "read-only show pages should stay public when generated"
    );
    assert!(routes.contains("#[get(\"/posts/new\", name = \"new\")]"));
    assert!(routes.contains("#[post(\"/posts\")]"));
    assert!(routes.contains("#[get(\"/posts/{id}/edit\", name = \"edit\")]"));
    // Browsers cannot submit PUT, so the HTML edit form posts to `/posts/{id}/update`.
    assert!(routes.contains("#[post(\"/posts/{id}/update\")]"));
    assert!(routes.contains("pub async fn new_form("));
    assert!(routes.contains("layout(\"New Post\""));
    assert!(routes.contains("posts::title.eq(new.title.clone())"));
    // `Ok(0)` affected rows means the id did not exist: 404, not a redirect.
    assert!(routes.contains("if updated == 0"));
    assert!(routes.contains("AutumnError::not_found_msg"));
    // The edit form targets the HTML update handler via the typed path helper (#1133),
    // not the JSON PUT endpoint.
    assert!(routes.contains("paths::update(*id)"));
    assert!(!routes.contains("/api/posts/{}\""));
    // PUT and DELETE live only in the generated JSON repository handlers.
    assert!(!routes.contains("#[put("));
    assert!(!routes.contains("#[delete("));
    assert!(routes.contains(r#"#[post("/posts/{id}/delete", name = "delete")]"#));
}

/// Companion to `execute_writes_a_routes_file_referencing_model`: a
/// `--live` scaffold's `update_stmt` DOES construct `Update{Model}`
/// (`render_update_changeset_expr`), so its import must stay — this is
/// the one branch `update_model_import` must render non-empty.
#[test]
fn live_scaffold_routes_file_imports_update_model() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            live: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("use crate::models::post::{Post, NewPost, UpdatePost};"),
        "{routes}"
    );
    assert!(routes.contains("UpdatePost {"), "{routes}");
}

/// A nullable field flips `is_nullable_form_field`'s body from a bare
/// `false` to a real `matches!` on its `name` argument — the parameter
/// must be named (not `_name`) in exactly this case, or the match arm
/// itself would not compile.
#[test]
fn scaffold_with_nullable_field_names_the_form_field_param() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "subtitle:Option<String>".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("fn is_nullable_form_field(name: &str) -> bool {"),
        "{routes}"
    );
    assert!(routes.contains("matches!(name, \"subtitle\")"), "{routes}");
}

// ── enum fields: form widgets, boundary validation, imports (#1030) ──

fn plan_and_execute_post_scaffold_with_status_enum(tmp: &TempDir) {
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "status:enum{draft,published,archived}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
}

#[test]
fn scaffold_create_form_renders_enum_select() {
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    // #1135: the derive sees an opaque enum type, so the scaffold overrides it with a
    // `Select` of its known variants plus a leading placeholder.
    assert!(
            routes.contains(
                ".override_field(\"status\", autumn_web::form::FieldControl::Select { options: vec![(\"\".into(), \"— Select —\".into()), (\"draft\".into(), \"Draft\".into()), (\"published\".into(), \"Published\".into()), (\"archived\".into(), \"Archived\".into())] })"
            ),
            "got:\n{routes}"
        );
}

#[test]
fn scaffold_edit_form_marks_current_enum_variant_selected() {
    // `From<&Post>` maps the stored variant to its wire token, which `select_input` marks
    // selected (#1124).
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains("Status::Draft => \"draft\".to_string()"),
        "got:\n{routes}"
    );
    assert!(
        routes.contains("Status::Published => \"published\".to_string()"),
        "got:\n{routes}"
    );
}

#[test]
fn scaffold_form_parses_enum_with_field_error() {
    // The enum field is a `String` on `PostForm`, parsed into the enum in
    // `into_new` with a 400 naming the field on an out-of-set value.
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(routes.contains("pub status: String,"), "got:\n{routes}");
    assert!(
        routes.contains("form.status.parse::<Status>()"),
        "got:\n{routes}"
    );
    assert!(
        routes.contains("AutumnError::bad_request_msg(format!(\"status: {err}\"))"),
        "got:\n{routes}"
    );
}

#[test]
fn scaffold_routes_import_enum_type() {
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    // Non-`--live`: no `UpdatePost` import.
    assert!(
        routes.contains("use crate::models::post::{Post, NewPost, Status};"),
        "got:\n{routes}"
    );
}

#[test]
fn scaffold_update_columns_set_enum_directly() {
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains("posts::status.eq(new.status.clone())"),
        "got:\n{routes}"
    );
}

#[test]
fn scaffold_default_enum_field_is_dropped_from_forms() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "status:enum{draft,published,archived}".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                defaults: vec!["status=draft".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    // A `--default` field is `#[default]` and absent from the derived `FormModel` list, so
    // a select override for it would dangle.
    assert!(
        !routes.contains(".override_field(\"status\""),
        "a --default field must be excluded from the create/edit forms: {routes}"
    );
}

#[test]
fn scaffold_query_on_enum_field_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "status:enum{draft,published}".into()],
        "20260427000000",
        &ScaffoldOptions {
            queries: vec!["find_by_status:status".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
}

#[test]
fn scaffold_enum_field_colliding_with_routes_import_is_rejected() {
    // `path:enum{a,b}` would import an enum `Path` beside the routes file's own
    // `autumn_web::extract::Path`: E0252.
    for field_name in ["path", "page", "bytes", "flash", "db"] {
        let tmp = project_with_main(default_main());
        let err = plan_scaffold(
            tmp.path(),
            "Post",
            &[format!("{field_name}:enum{{a,b}}")],
            "20260427000000",
        )
        .unwrap_err();
        assert!(
            matches!(err, GenerateError::InvalidField { .. }),
            "expected '{field_name}' to be rejected"
        );
    }
}

#[test]
fn scaffold_enum_field_named_to_string_is_rejected() {
    // An imported enum `ToString` shadows the prelude trait in the nullable edit-form
    // value `row.to_string.as_ref().map(ToString::to_string)`, which then fails to compile.
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["to_string:Option<enum{a,b}>".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
}

#[test]
fn scaffold_enum_field_named_changeset_is_rejected() {
    // The pascalized enum would collide with the routes file's
    // `use autumn_web::form::{Changeset, IntoChangeset};` (#1124): E0252.
    for field_name in ["changeset", "into_changeset"] {
        let tmp = project_with_main(default_main());
        let err = plan_scaffold(
            tmp.path(),
            "Post",
            &[format!("{field_name}:enum{{a,b}}")],
            "20260427000000",
        )
        .unwrap_err();
        assert!(
            matches!(err, GenerateError::InvalidField { .. }),
            "expected '{field_name}' to be rejected"
        );
    }
}

#[test]
fn scaffold_enum_field_named_submit_token_is_rejected() {
    // These pascalize to `SubmitToken` / `SubmitFormField`, colliding with the
    // `use autumn_web::security::{…}` import in every non-`--api` routes file
    // (#1360): E0252.
    for field_name in ["submit_token", "submit_form_field"] {
        let tmp = project_with_main(default_main());
        let err = plan_scaffold(
            tmp.path(),
            "Post",
            &[format!("{field_name}:enum{{a,b}}")],
            "20260427000000",
        )
        .unwrap_err();
        assert!(
            matches!(err, GenerateError::InvalidField { .. }),
            "expected '{field_name}' to be rejected"
        );
    }
}

#[test]
fn scaffold_enum_field_colliding_with_generated_form_struct_is_rejected() {
    // `post_form` on model `Post` pascalizes to `PostForm`, colliding with the
    // generated `pub struct PostForm` changeset form (#1124).
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["post_form:enum{a,b}".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
}

#[test]
fn scaffold_enum_field_colliding_with_routes_import_is_accepted_for_api_only() {
    // `--api` scaffolds never emit `src/routes/<plural>.rs`, so the
    // routes-file reserved names don't apply.
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["path:enum{a,b}".into()],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn scaffold_enum_field_named_redirect_is_accepted_and_routes_fully_qualify_redirect() {
    // `Redirect` is not reserved (users may name an enum `Redirect`), so the
    // handlers fully-qualify `autumn_web::Redirect` instead of importing it;
    // an import would collide with the model's `Redirect` enum (E0252).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["redirect:enum{a,b}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("Redirect}"),
        "expected the enum `Redirect` to be imported from crate::models: {routes}"
    );
    assert!(
        !routes.contains("use autumn_web::Redirect;"),
        "routes must not import the framework Redirect (would collide): {routes}"
    );
    assert!(
        routes.contains("autumn_web::Redirect::to("),
        "redirect handlers must fully-qualify autumn_web::Redirect::to: {routes}"
    );
    assert!(
        routes.contains("-> AutumnResult<autumn_web::Redirect>"),
        "destroy handler must fully-qualify its return type: {routes}"
    );
}

// ── enum field: nullable (issue #1030) ──────────────────────────────────

fn plan_and_execute_post_scaffold_with_nullable_status_enum(tmp: &TempDir) {
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "status:Option<enum{draft,published}>".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
}

#[test]
fn scaffold_nullable_enum_create_form_has_unset_placeholder() {
    // A nullable enum's select gets an "— Unset —" blank option (#1124).
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_nullable_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
            routes.contains(
                ".override_field(\"status\", autumn_web::form::FieldControl::Select { options: vec![(\"\".into(), \"— Unset —\".into()), (\"draft\".into(), \"Draft\".into()), (\"published\".into(), \"Published\".into())] })"
            ),
            "got:\n{routes}"
        );
}

#[test]
fn scaffold_nullable_enum_edit_form_seed_maps_option_variant() {
    // The `From<&Post>` seed maps `Option<Status>` to an `Option<String>`
    // token so the select marks the matching option (#1124).
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_nullable_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
            routes.contains(
                "status: row.status.as_ref().map(|value| match value { Status::Draft => \"draft\".to_string(), Status::Published => \"published\".to_string(), }),"
            ),
            "got:\n{routes}"
        );
}

#[test]
fn scaffold_nullable_enum_form_is_option_string_with_transpose() {
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_nullable_status_enum(&tmp);
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains("pub status: Option<String>,"),
        "got:\n{routes}"
    );
    assert!(
        routes.contains("form.status.as_deref()") && routes.contains(".transpose()"),
        "got:\n{routes}"
    );
}

#[test]
fn execute_writes_csrf_aware_form_handlers() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains(
        "use autumn_web::security::{CsrfFormField, CsrfToken, SubmitFormField, SubmitToken};"
    ));
    assert!(routes.contains("pub async fn new_form("));
    assert!(routes.contains("csrf: Option<CsrfToken>"));
    assert!(routes.contains("csrf_field: Option<CsrfFormField>"));
    // The create/edit form carries the token and the configured field name.
    assert!(routes.contains("form = form.csrf(csrf.token());"));
    assert!(routes.contains("form = form.csrf_field_name(field.0.as_str());"));
    assert!(routes.contains("pub async fn edit_form("));
    // So does the delete confirm dialog's form.
    assert!(routes.contains("csrf.as_ref().map(|token| token.token()).unwrap_or_default()"));
    assert!(routes.contains(
        "Some(field) => delete_confirm.csrf_field(field.0.as_str()), None => delete_confirm"
    ));
    // Nothing in the default scaffold calls `csrf_input`, so it is not emitted:
    // a dead helper would warn in every new app.
    assert!(!routes.contains("csrf_input("), "{routes}");
    // #1360: the submit token's hidden field name comes from the configured
    // `security.submit_token.field_name` at runtime, so a custom name still
    // matches what `SubmitTokenLayer` scans for.
    assert!(routes.contains("fn submit_token_input("));
    assert!(routes.contains(
        "let submit_field_name = field.map(|field| field.0.as_str()).unwrap_or(\"_submit_token\");"
    ));
    assert!(
        routes.contains(
            "input type=\"hidden\" name=(submit_field_name) value=(submit_token.token());"
        )
    );
    assert!(!routes.contains("name=\"_submit_token\""));
    assert!(routes.contains("submit_token: Option<SubmitToken>"));
    assert!(routes.contains("submit_field: Option<SubmitFormField>"));
    assert!(routes.contains("submit_token.as_ref()"));
    assert!(routes.contains("submit_field.as_ref()"));
    assert!(routes.contains("submit_token_input(submit_token, submit_field)"));
    // `SubmitTokenLayer` scans only the start of the body, so the token is
    // prepended: after a large field it could fall past the scan cap.
    assert!(
        routes.contains("form.prepend(submit_token_input(submit_token, submit_field))"),
        "standard form must prepend the submit token, not append it:\n{routes}"
    );
    assert!(
        !routes.contains("form.append(submit_token_input"),
        "submit token must not be appended after derived fields:\n{routes}"
    );
}

// ── Changeset validation round-trip (issue #1124) ──────────────────
//
// A rejected submission re-renders the form at 422 with the input kept and
// per-field errors inline. Handlers build a `Changeset` from a public
// `{Pascal}Form` (Serialize + Validate + Default).

#[test]
fn execute_writes_model_form_struct() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec!["title=length:min=1".into()],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("pub struct PostForm"),
        "generator must emit a named, public form struct: {routes}"
    );
    assert!(
        routes.contains("serde::Serialize"),
        "PostForm must derive Serialize so Changeset::field_value can \
             repopulate inputs: {routes}"
    );
    assert!(
        routes.contains("validator::Validate"),
        "PostForm must derive Validate so into_changeset() validates: {routes}"
    );
    assert!(
        routes.contains("autumn_web::Input)]\n#[input(submit = secured)]\npub struct PostForm"),
        "PostForm must declare that only a signed-in user submits it, as the \
             `#[secured]` create and update routes require: {routes}"
    );
    assert!(
        routes.contains("Default"),
        "PostForm must derive Default for the blank new-form changeset: {routes}"
    );
    assert!(
        routes.contains("#[validate(length(min = 1))]"),
        "PostForm must echo the declared validation rule: {routes}"
    );
    assert!(
        routes.contains("impl From<&Post> for PostForm"),
        "generator must emit a From<&Row> to seed the edit-form changeset: {routes}"
    );
}

#[test]
fn execute_writes_changeset_validated_create_handler() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec!["title=length:min=1".into()],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("into_changeset()"),
        "create/update must build a changeset from the submission: {routes}"
    );
    assert!(
        routes.contains("is_valid()"),
        "handler must branch on changeset validity: {routes}"
    );
    assert!(
        routes.contains("StatusCode::UNPROCESSABLE_ENTITY"),
        "handler must respond 422 on a rejected submission: {routes}"
    );
    // Only validator failures take the 422 path; an undecodable body still
    // 400s in `decode_form`.
    assert!(
        routes.contains("into_response()"),
        "the changeset re-render returns a Response, not a bare Markup 400: {routes}"
    );
}

#[test]
fn execute_new_and_edit_forms_render_via_form_for() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "rank:i32".into(),
            "published:bool".into(),
            "published_at:NaiveDateTime".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec!["title=length:min=1".into()],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    // #1135: new/edit render through one `form_for` helper; per-column
    // control choice lives in the derived `FormModel` descriptors.
    let new_form_start = routes
        .find("pub async fn new_form")
        .expect("new_form handler");
    let create_start = routes.find("pub async fn create(").expect("create handler");
    let new_form_body = &routes[new_form_start..create_start];
    assert_eq!(
        new_form_body.matches("post_form_for(&changeset").count(),
        1,
        "the new view must render via exactly one form_for call: {new_form_body}"
    );
    let edit_form_start = routes
        .find("pub async fn edit_form")
        .expect("edit_form handler");
    let update_start = routes.find("pub async fn update(").expect("update handler");
    let edit_form_body = &routes[edit_form_start..update_start];
    assert_eq!(
        edit_form_body.matches("post_form_for(&changeset").count(),
        1,
        "the edit view must render via exactly one form_for call: {edit_form_body}"
    );
    for helper in [
        "required_text_input",
        "required_number_input",
        "checkbox_input",
        "required_datetime_input",
    ] {
        assert!(
            !routes.contains(&format!("autumn_web::form::{helper}(&changeset")),
            "no per-field {helper} lines may remain: {routes}"
        );
    }
    assert!(
        !routes.contains(r#"input type="text" name="title""#),
        "standard fields must no longer be hand-rolled: {routes}"
    );
}

#[test]
fn execute_live_validation_inline_posts_drop_the_submit_token() {
    // #1360: inline validation posts with `hx-include="closest form"`, which
    // would send the one-time `_submit_token` to `/validate/...` and consume
    // it, so the real submit would replay the fragment. The input drops it via
    // `hx-params="not _submit_token"`.
    let tmp = project_with_main(default_main());
    // The DSL constraint derives a `length` rule, so `title` is validated.
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String{min=3,max=120}".into()],
        "20260427000000",
        &ScaffoldOptions {
            live_validation: true,
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains(".hx(\"post\", paths::validate_title())"),
        "title must keep its htmx inline-validation wiring via `.hx()`:\n{routes}"
    );
    assert!(
        routes.contains(".hx(\"params\", \"not _submit_token\")"),
        "live-validation inputs must drop _submit_token from the inline POST:\n{routes}"
    );
    // The validate handler returns the same fragment, so it carries the filter too.
    let validate_title = &routes[routes
        .find("pub async fn validate_title(")
        .expect("validate_title handler")..];
    assert!(
        validate_title[..validate_title[1..]
            .find("#[post(")
            .map_or(validate_title.len(), |rel| rel + 1)]
            .contains(".hx(\"params\", \"not _submit_token\")"),
        "the validate_title fragment must also drop the submit token:\n{validate_title}"
    );
    assert!(
        routes.contains("submit_token_input(submit_token.as_ref(), submit_field.as_ref())"),
        "the create/update form must still carry the submit token:\n{routes}"
    );

    // #1951: htmx swaps `outerHTML` on the field wrapper, so the form's field
    // and the `validate_title` fragment must match. Compare the two
    // `title-field` blocks with leading whitespace trimmed (maud drops it).
    let extract_block = |src: &str, start: usize| -> String {
        let open = src[start..].find('{').expect("wrapper `{`") + start;
        let mut depth = 0usize;
        for (i, ch) in src[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[start..=open + i].to_owned();
                    }
                }
                _ => {}
            }
        }
        panic!("unbalanced wrapper block");
    };
    let normalize =
        |block: &str| -> String { block.lines().map(str::trim).collect::<Vec<_>>().join("\n") };
    let form_start = routes
        .find("div id=\"title-field\"")
        .expect("form title-field");
    let form_block = extract_block(&routes, form_start);
    let frag_offset = routes
        .find("pub async fn validate_title(")
        .expect("validate_title handler");
    let frag_start = frag_offset
        + routes[frag_offset..]
            .find("div id=\"title-field\"")
            .expect("fragment title-field");
    let frag_block = extract_block(&routes, frag_start);
    assert_eq!(
        normalize(&form_block),
        normalize(&frag_block),
        "the initial-rendered field and the validate_title fragment must be \
             byte-identical (modulo insignificant whitespace) for the htmx \
             outerHTML swap"
    );
}

#[test]
fn execute_writes_edit_form_with_prefilled_values_and_nullable_optional_inputs() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "subtitle:Option<String>".into(),
            "views:Option<i64>".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    // The edit form is prefilled through a changeset seeded by `From<&Post>` (#1124).
    assert!(
        routes.contains("impl From<&Post> for PostForm"),
        "edit form must seed a changeset from the loaded row: {routes}"
    );
    assert!(
        routes.contains("title: row.title.clone(),"),
        "seed must copy required fields from the loaded row: {routes}"
    );
    assert!(
        routes.contains("subtitle: row.subtitle.clone(),"),
        "seed must copy nullable text fields from the loaded row: {routes}"
    );
    assert!(
        routes.contains("views: row.views.clone(),"),
        "seed must copy nullable numeric fields from the loaded row: {routes}"
    );
    // The derived `FormModel` descriptors already render `Option<i64>` as an
    // optional number input.
    assert!(
        !routes.contains(".override_field(\"views\""),
        "plain numeric fields need no form_for override: {routes}"
    );
}

#[test]
fn execute_writes_form_decoder_that_drops_blank_nullable_fields() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "nickname:Option<String>".into(),
            "views:Option<i64>".into(),
            "published_at:Option<NaiveDateTime>".into(),
            "token:Option<Uuid>".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("use autumn_web::reexports::axum::body::Bytes;"),
        "generated routes must be able to inspect raw form bytes: {routes}"
    );
    // #1830: mutating handlers record-authorize, so they take `State` and
    // `Session`; the body-consuming `Bytes` extractor must stay last.
    assert!(
            routes.contains("pub async fn create(flash: Flash, csrf: Option<CsrfToken>, csrf_field: Option<CsrfFormField>, submit_token: Option<SubmitToken>, submit_field: Option<SubmitFormField>, mut db: Db, \n    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,\n    session: autumn_web::session::Session,\n    body: Bytes)"),
            "create must decode after blank nullable normalization: {routes}"
        );
    assert!(
            routes.contains(
                "pub async fn update(\n    flash: Flash,\n    csrf: Option<CsrfToken>,\n    csrf_field: Option<CsrfFormField>,\n    submit_token: Option<SubmitToken>,\n    submit_field: Option<SubmitFormField>,\n    id: Path<i64>,\n    mut db: Db,\n    autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,\n    session: autumn_web::session::Session,\n    body: Bytes,\n)"
            ),
            "update must decode after blank nullable normalization: {routes}"
        );
    assert!(
        routes.contains("let form = decode_form(body)?;"),
        "handlers must use the generated decoder: {routes}"
    );
    assert!(
        routes.contains(r#"matches!(name, "nickname" | "views" | "published_at" | "token")"#),
        "decoder must drop blank submissions for every nullable field: {routes}"
    );
}

#[test]
fn execute_writes_a_repository_with_json_api_attribute() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(repo.contains("#[autumn_web::repository(Post, api = \"/api/posts\")]"));
    assert!(repo.contains("pub trait PostRepository"));
}

#[test]
fn execute_updates_main_rs_with_mods_and_routes() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(main.contains("mod models;"));
    assert!(main.contains("mod routes;"));
    assert!(main.contains("mod schema;"));
    assert!(main.contains("mod repositories;"));
    assert!(main.contains("routes::posts::index"));
    assert!(main.contains("routes::posts::show"));
    assert!(main.contains("routes::posts::new_form"));
    assert!(main.contains("routes::posts::create"));
    assert!(main.contains("routes::posts::edit_form"));
    assert!(main.contains("routes::posts::update"));
    assert!(main.contains("routes::posts::destroy"));
    assert!(main.contains("repositories::post::post_api_list"));
    assert!(main.contains("repositories::post::post_api_get"));
    assert!(!main.contains("repositories::post::post_api_create"));
    assert!(!main.contains("repositories::post::post_api_update"));
    assert!(!main.contains("repositories::post::post_api_delete"));
}

#[test]
fn scaffold_emits_flash_messages_and_destroy_handler() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("use autumn_web::flash::{Flash, flash_messages};"),
        "routes file must import Flash and flash_messages: {routes}"
    );
    assert!(routes.contains(r#"flash.success("Post created")"#));
    assert!(routes.contains(r#"flash.success("Post updated")"#));
    assert!(routes.contains(r#"flash.success("Post deleted")"#));
    // Destroy is a POST so a plain HTML form can reach it.
    assert!(routes.contains("pub async fn destroy("));
    assert!(routes.contains(r#"#[post("/posts/{id}/delete", name = "delete")]"#));
    // The edit page's delete control uses the typed path helper (#1133).
    assert!(routes.contains("paths::delete(*id)"));
    // #1130: views render through the app's shared `crate::layout`.
    assert!(
        !routes.contains("fn layout(title: &str, flash: Markup, content: Markup)"),
        "standard scaffold must not define a private layout stub: {routes}"
    );
    assert!(
        !routes.contains("Replace with your real layout"),
        "the private-layout doc comment must be gone: {routes}"
    );
    assert!(
        routes.contains("crate::layout("),
        "views must render through the shared crate::layout: {routes}"
    );
    // #1240: flash renders through the shared accessible helper.
    assert!(
        !routes.contains("flash.render().await"),
        "flash must not use the old flash.render() path: {routes}"
    );
    assert!(
        routes.contains("flash_messages(&flash.consume().await)"),
        "flash must render through the shared flash_messages() helper: {routes}"
    );

    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        main.contains("routes::posts::destroy"),
        "main.rs must register the destroy route: {main}"
    );
}

/// Issue #1130, AC 1/2/6: every scaffolded view (`index`, `show`,
/// `new_form`, `edit_form`) renders through the application's shared
/// `crate::layout(title, current_path, flash, content)` with the correct
/// four arguments, and the private layout stub (and its "Replace with your
/// real layout" comment) is gone.
#[test]
fn scaffold_views_render_through_shared_layout() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        !routes.contains("fn layout("),
        "no private layout may be defined in the routes file: {routes}"
    );
    assert!(
        !routes.contains("Replace with your real layout"),
        "the private-layout doc comment must be gone: {routes}"
    );

    assert!(
        routes.contains(
            "crate::layout(\"Post index\", \"/posts\", flash_messages(&flash.consume().await),"
        ),
        "index must render through crate::layout with current_path: {routes}"
    );
    assert!(
            routes.contains("crate::layout(&format!(\"Post #{}\", row.id), \"/posts\", flash_messages(&flash.consume().await),"),
            "show must render through crate::layout with current_path: {routes}"
        );
    assert!(
        routes.contains(
            "crate::layout(\"New Post\", \"/posts/new\", flash_messages(&flash.consume().await),"
        ),
        "new_form must render through crate::layout with current_path: {routes}"
    );
    assert!(
            routes.contains("crate::layout(&format!(\"Edit Post #{}\", *id), \"/posts\", flash_messages(&flash.consume().await),"),
            "edit_form must render through crate::layout with current_path: {routes}"
        );
}

/// Issue #1240 (create/update sub-AC): the write-path re-render branches of
/// `create` and `update` render pending flash through the shared
/// `flash_messages()` helper (accessible role/aria-live), not the bare
/// `flash.render()`.
#[test]
fn scaffold_create_update_render_flash_via_shared_helper() {
    let tmp = project_with_main(default_main());
    // A `unique` field adds the create/update 422 re-render branches.
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String:unique".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("use autumn_web::flash::{Flash, flash_messages};"),
        "routes must import the shared flash_messages helper: {routes}"
    );
    assert!(
        !routes.contains("flash.render()"),
        "no view may use the older flash.render(): {routes}"
    );
    let occurrences = routes
        .matches("flash_messages(&flash.consume().await)")
        .count();
    assert!(
        occurrences >= 4,
        "index/show/new/edit (and the create/update re-renders) must all use \
             flash_messages; found {occurrences} occurrences: {routes}"
    );
}

/// Issue #1130, AC 3: generating multiple resources into the same app
/// produces zero duplicated layout definitions — no generated routes file
/// defines `layout` anymore.
#[test]
fn scaffold_multiple_resources_have_no_duplicate_layout() {
    let tmp = project_with_main(default_main());
    for (name, ts) in [("Post", "20260427000000"), ("Comment", "20260427000001")] {
        let plan = plan_scaffold(tmp.path(), name, &["title:String".into()], ts).unwrap();
        plan.execute(Flags::default()).unwrap();
    }
    let posts = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let comments = fs::read_to_string(tmp.path().join("src/routes/comments.rs")).unwrap();
    assert!(
        !posts.contains("fn layout(") && !comments.contains("fn layout("),
        "no generated routes file may define its own layout"
    );
}

/// Issue #1130, AC 4: scaffolding HTML views into an app with no shared
/// `pub fn layout` fails with an actionable error rather than emitting
/// routes that reference a nonexistent layout.
#[test]
fn scaffold_without_shared_layout_errors() {
    let tmp = project_with_main(main_without_layout());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap_err();
    match err {
        GenerateError::Config(msg) => {
            assert!(
                msg.contains("pub fn layout") && msg.contains("autumn new"),
                "error must be actionable about the missing shared layout: {msg}"
            );
        }
        other => panic!("expected an actionable Config error, got: {other:?}"),
    }
}

/// Issue #1834: the shared-layout preflight is a generate-time guard only —
/// it must NOT fire on the `autumn destroy scaffold` / revert path, or
/// cleanup would hard-fail in a project whose shared `pub fn layout` is
/// missing or renamed (e.g. one scaffolded by an older CLI), stranding the
/// generated files. The revert-only plan builder must therefore succeed even
/// when `src/main.rs` exposes no shared 4-arg layout, while still planning
/// the routes file it will remove.
#[test]
fn scaffold_for_revert_succeeds_without_shared_layout() {
    let tmp = project_with_main(main_without_layout());
    let plan = plan_scaffold_with_options_for_revert(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions::default(),
    )
    .expect("destroy scaffold must build its revert plan without a shared layout");
    assert!(
        plan.actions.iter().any(|a| {
            a.path()
                .display()
                .to_string()
                .replace('\\', "/")
                .ends_with("src/routes/posts.rs")
        }),
        "revert plan should still include the HTML routes file it will remove"
    );

    // The layout guard is bypassed only for revert: generating over the same
    // project still fails.
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(
        matches!(err, GenerateError::Config(ref msg) if msg.contains("pub fn layout")),
        "generate path must still reject a missing shared layout: {err:?}"
    );
}

/// Issue #1130, AC 4: live scaffolds emit their OWN private 3-arg
/// `fn layout` and never call `crate::layout`, so the shared-layout
/// preflight must not run for them. Scaffolding `--live` into an app with
/// no shared `pub fn layout` must succeed (reach route generation) rather
/// than wrongly returning the shared-layout Config error.
#[test]
fn scaffold_live_without_shared_layout_succeeds() {
    let tmp = project_with_main(main_without_layout());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            live: true,
            ..Default::default()
        },
    )
    .expect("live scaffold is self-contained and needs no shared layout");
    assert!(
        plan.actions.iter().any(|a| {
            a.path()
                .display()
                .to_string()
                .replace('\\', "/")
                .ends_with("src/routes/posts.rs")
        }),
        "live scaffold must still plan an HTML routes file"
    );
}

/// Issue #1130, AC 4: a `pub fn layout` with the wrong arity (e.g. an older
/// 2-arg `pub fn layout(title, content)`) does NOT match the 4-arg
/// `crate::layout(title, current_path, flash, content)` the scaffold emits,
/// so the routes would fail to compile. Detect this at preflight and return
/// the actionable Config error rather than passing on a mismatched layout.
#[test]
fn scaffold_with_wrong_arity_layout_errors() {
    let wrong_arity_main = r#"use autumn_web::prelude::*;

pub fn layout(title: &str, content: maud::Markup) -> maud::Markup {
    maud::html! {
        title { (title) }
        (content)
    }
}

#[get("/")]
async fn index() -> &'static str { "ok" }

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(routes![index])
        .run()
        .await;
}
"#;
    let tmp = project_with_main(wrong_arity_main);
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap_err();
    match err {
        GenerateError::Config(msg) => {
            assert!(
                msg.contains("pub fn layout") && msg.contains("autumn new"),
                "a 2-arg `pub fn layout` must not satisfy the shared-layout \
                     check; error must stay actionable: {msg}"
            );
        }
        other => panic!("expected an actionable Config error, got: {other:?}"),
    }
}

/// Issue #1130, AC 4: a decoy `pub fn layout_sidebar` (a name that merely
/// starts with `layout`) must NOT satisfy the shared-layout check — only a
/// real 4-arg `pub fn layout(...)` counts. Scaffolding against such an app
/// still fails with the actionable Config error.
#[test]
fn scaffold_with_decoy_layout_prefix_errors() {
    let decoy_main = r#"use autumn_web::prelude::*;

pub fn layout_sidebar(title: &str) -> maud::Markup {
    maud::html! { title { (title) } }
}

#[get("/")]
async fn index() -> &'static str { "ok" }

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(routes![index])
        .run()
        .await;
}
"#;
    let tmp = project_with_main(decoy_main);
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap_err();
    match err {
        GenerateError::Config(msg) => {
            assert!(
                msg.contains("pub fn layout") && msg.contains("autumn new"),
                "a `layout_sidebar` decoy must not satisfy the shared-layout \
                     check; error must stay actionable: {msg}"
            );
        }
        other => panic!("expected an actionable Config error, got: {other:?}"),
    }
}

/// Issue #1130, AC 4: a commented-out `pub fn layout` decoy that appears on
/// a line ABOVE the real 4-arg `pub fn layout(...)` must NOT short-circuit
/// the shared-layout check. The scanner must ignore the commented match and
/// find the real one, so the scaffold succeeds (reaches route generation).
#[test]
fn scaffold_layout_commented_decoy_above_real_is_accepted() {
    let commented_then_real = r#"use autumn_web::prelude::*;

// pub fn layout(title, content) -- old 2-arg signature, kept for reference
pub fn layout(title: &str, current_path: &str, flash: maud::Markup, content: maud::Markup) -> maud::Markup {
    let _ = (current_path, flash);
    maud::html! {
        title { (title) }
        (content)
    }
}

#[get("/")]
async fn index() -> &'static str { "ok" }

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(routes![index])
        .run()
        .await;
}
"#;
    let tmp = project_with_main(commented_then_real);
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .expect("a real 4-arg layout below a commented decoy must satisfy the check");
    assert!(
        plan.actions.iter().any(|a| {
            a.path()
                .display()
                .to_string()
                .replace('\\', "/")
                .ends_with("src/routes/posts.rs")
        }),
        "scaffold must plan an HTML routes file when a real shared layout exists"
    );
}

/// Issue #1130, AC 4: a `pub fn layout(...)` token that only appears inside a
/// comment (with no real crate-root layout function) must NOT satisfy the
/// shared-layout check — the generated routes would call a nonexistent
/// `crate::layout`. The scanner must ignore commented tokens and still fail
/// with the actionable Config error.
#[test]
fn scaffold_layout_only_in_comment_errors() {
    let only_comment_main = r#"use autumn_web::prelude::*;

// pub fn layout(title, current_path, flash, content) -- TODO: add a shared layout
#[get("/")]
async fn index() -> &'static str { "ok" }

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(routes![index])
        .run()
        .await;
}
"#;
    let tmp = project_with_main(only_comment_main);
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap_err();
    match err {
        GenerateError::Config(msg) => {
            assert!(
                msg.contains("pub fn layout") && msg.contains("autumn new"),
                "a commented-only `pub fn layout` must not satisfy the \
                     shared-layout check; error must stay actionable: {msg}"
            );
        }
        other => panic!("expected an actionable Config error, got: {other:?}"),
    }
}

/// Issue #1130, AC 4: `--api` scaffolds emit no HTML views, so they need no
/// shared layout and must still succeed against a layout-less app.
#[test]
fn scaffold_api_only_without_layout_succeeds() {
    let tmp = project_with_main(main_without_layout());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .expect("api-only scaffold needs no shared layout");
    plan.execute(Flags::default()).unwrap();
    assert!(
        !tmp.path().join("src/routes/posts.rs").exists(),
        "api-only scaffold must not emit an HTML routes file"
    );
}

#[test]
fn execute_writes_smoke_test() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(test.contains("posts_index_renders_scaffolded_rows"));
    assert!(!test.contains("AUTUMN_TEST_SESSION_COOKIE"));
    assert!(!test.contains("Cookie: {session_cookie}"));
    assert!(test.contains("/posts"));
}

// ── write-path CRUD smoke tests (issue #1127) ─────────────────────────

#[test]
fn smoke_test_emits_write_path_crud_and_validation_rerender() {
    // #1127: the write path and the validation re-render are covered even
    // with no `--validate` rules; the stand-in carries its own validated field.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();

    assert!(
        test.contains("async fn posts_write_path_crud()"),
        "write-path CRUD test must be emitted: {test}"
    );

    assert!(
        test.contains(".post(\"/posts\")"),
        "must POST to the create route: {test}"
    );
    assert!(
        test.contains(".assert_status(303)"),
        "create/update/delete must assert a 302/303 redirect: {test}"
    );
    assert!(
        test.contains(".assert_header(\"location\", \"/posts\")"),
        "redirects must be asserted to target the index route: {test}"
    );

    assert!(
        test.contains(".post(\"/posts/1/update\")"),
        "must POST to the update route: {test}"
    );

    assert!(
        test.contains(".post(\"/posts/1/delete\")"),
        "must POST to the HTML delete action: {test}"
    );

    assert!(
        test.contains(".assert_status(422)"),
        "invalid create must re-render at 422: {test}"
    );
    assert!(
        test.contains("role=\\\"alert\\\""),
        "invalid create must assert an inline (role=\"alert\") error: {test}"
    );
}

#[test]
fn write_path_smoke_test_emits_redirect_persist_and_validation_shapes() {
    // Checks only the emitted text: the constructs that let the generated test
    // fail on a broken handler. `tests/generate.rs`
    // (`generated_validated_scaffold_round_trip_test_passes`) runs it.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();

    // A real 303, not a 200 meta-refresh, so `assert_status(303)` can fail.
    assert!(
        test.contains("Redirect::to(\"/posts\")"),
        "create/update/delete stand-ins must issue a real redirect: {test}"
    );
    // A cross-request store makes persistence observable on re-read.
    assert!(
        test.contains("STORE.lock().unwrap()"),
        "handlers must read/write the shared store so persistence is observable: {test}"
    );
    assert!(
        test.contains("store.push(") && test.contains(".retain("),
        "create must persist and delete must remove from the store: {test}"
    );
    assert!(
        test.contains("form.into_valid()"),
        "create must validate the submission through the real changeset round-trip: {test}"
    );
    assert!(
        test.contains(".assert_body_contains(\"1 row(s)\")")
            && test.contains(".assert_body_contains(\"0 row(s)\")"),
        "reads must assert the row count so persistence/removal is observable: {test}"
    );
}

#[test]
fn write_path_smoke_test_emits_csrf_posture_note() {
    // `TestApp` disables CSRF by default; the emitted test says so, so the
    // missing `_csrf` field reads as intentional (#1127).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        test.contains("CSRF"),
        "the write-path test must document its CSRF posture: {test}"
    );
}

// ── in-process TestApp/TestClient smoke test (issue #1023) ────────────

#[test]
fn smoke_test_uses_in_process_test_app_not_tcp_stream() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();

    assert!(
        test.contains("autumn_web::test::{TestApp, TestClient, TestDb}"),
        "smoke test must use the TestApp/TestClient/TestDb harness: {test}"
    );
    assert!(
        !test.contains("TcpStream"),
        "smoke test must not hand-roll a raw TCP request: {test}"
    );
    assert!(
        !test.contains("AUTUMN_TEST_BASE_URL"),
        "smoke test must not gate on a running server's base URL: {test}"
    );
    assert!(
        !test.contains("eprintln!(\"skipping"),
        "smoke test must not silently skip via an env-gated return: {test}"
    );

    // A Docker-backed test shows as `ignored`, never as a silent pass.
    assert!(
        test.contains("#[ignore = \"requires Docker"),
        "DB-backed smoke test must be explicitly #[ignore]d with a reason: {test}"
    );

    assert!(test.contains(".assert_ok()"));
    assert!(test.contains(".assert_body_contains(\"Posts\")"));
}

#[test]
fn smoke_test_index_handler_returns_wrong_status_fails_the_assertion() {
    // The handler renders real Markup and queries the DB, so a wrong status
    // or missing heading makes `assert_ok`/`assert_body_contains` fail.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();

    assert!(
        test.contains("Ok(html! {"),
        "handler must actually render Markup that assert_body_contains can inspect: {test}"
    );
    assert!(
        test.contains("h1 { \"Posts\" }"),
        "handler must render the heading the test asserts on: {test}"
    );
    // A failing query propagates via `?` as a non-200, which `assert_ok()` catches.
    assert!(test.contains(".get_result(&mut db).await?;"));
}

#[test]
fn smoke_test_wires_dev_dependency_test_support() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("[dev-dependencies]"),
        "Cargo.toml must have a [dev-dependencies] section: {cargo}"
    );
    assert!(
        cargo.contains("test-support"),
        "Cargo.toml must enable autumn-web's test-support feature for TestDb: {cargo}"
    );
    let deps_section = cargo.split("[dev-dependencies]").next().unwrap();
    assert!(
        !deps_section.contains("test-support"),
        "test-support must stay out of [dependencies]: {cargo}"
    );
}

#[test]
fn destroying_the_only_scaffold_keeps_pre_existing_test_support_another_test_still_uses() {
    // #1048: `test-support` was already enabled for a hand-written test, so
    // the scaffold made no Cargo.toml edit. Its revert is still recorded and
    // must not strip the feature.
    let tmp = project_with_main(default_main());
    fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname=\"x\"\n\n[dev-dependencies]\nautumn-web = { version = \"0.6\", features = [\"test-support\"] }\n",
        )
        .unwrap();
    fs::create_dir_all(tmp.path().join("tests")).unwrap();
    fs::write(
            tmp.path().join("tests/hand_written.rs"),
            "#[tokio::test]\nasync fn it_works() {\n    let _db = autumn_web::test::TestDb::shared().await;\n}\n",
        )
        .unwrap();

    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();

    let destroy_plan = plan_scaffold(tmp.path(), "Post", &[], "99999999999999").unwrap();
    destroy_plan.revert(Flags::default()).unwrap();

    let cargo_after = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo_after.contains("test-support"),
        "pre-existing test-support must survive — the hand-written test still uses \
             TestDb: {cargo_after}"
    );
}

#[test]
fn smoke_test_wires_dev_dependency_tokio_test_features() {
    // #1023: `#[tokio::test]` needs tokio's `rt` and `macros`. A project not
    // made by `autumn new` has no tokio dev-dependency, and `#[ignore]`d
    // tests still compile.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    let tokio_line = cargo
        .lines()
        .find(|l| l.trim_start().starts_with("tokio"))
        .unwrap_or_else(|| panic!("Cargo.toml must have a tokio dev-dependency: {cargo}"));
    assert!(
        tokio_line.contains("\"rt\"") && tokio_line.contains("\"macros\""),
        "tokio dev-dependency must enable rt and macros for #[tokio::test]: {tokio_line}"
    );
}

#[test]
fn delete_button_has_destructive_confirmation() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    // The default CSP is `script-src 'self'` with no `'unsafe-inline'`, so the
    // browser blocks an inline `onclick="return confirm(..)"` and the form
    // submits with no prompt. The confirm must be the server-rendered dialog.
    assert!(
        routes.contains("autumn_web::widgets::confirm_action(\"delete-post\""),
        "delete must go through the confirm_action dialog: {routes}"
    );
    assert!(
        !routes.contains("onclick="),
        "an inline onclick confirm is blocked by the default CSP: {routes}"
    );
    assert!(
        routes.contains(".title(\"Delete this Post?\")"),
        "the dialog must ask the same question the old prompt did: {routes}"
    );
}

#[test]
fn smoke_test_write_path_stays_in_process_never_over_a_socket() {
    // Write-path tests (#1127) run in-process through `TestApp`, never over
    // a socket gated on an env var that silently skips when unset (#1023).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        !test.contains("TcpStream"),
        "write-path tests must not hand-roll a raw TCP request: {test}"
    );
    assert!(
        !test.contains("AUTUMN_TEST_BASE_URL"),
        "write-path tests must not gate on a running server's base URL: {test}"
    );
    assert_eq!(
        test.matches("#[tokio::test]").count(),
        3,
        "expected the read smoke test, the write-path CRUD test and the CSV \
             export test: {test}"
    );
    assert!(test.contains("posts_index_renders_scaffolded_rows"));
    assert!(test.contains("posts_write_path_crud"));
    assert!(test.contains("posts_export_csv_downloads_a_spreadsheet"));
}

#[test]
fn dry_run_does_not_modify_main() {
    let tmp = project_with_main(default_main());
    let original = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags {
        dry_run: true,
        force: false,
    })
    .unwrap();
    let after = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert_eq!(original, after);
}

#[test]
fn collision_lists_existing_files_without_force() {
    let tmp = project_with_main(default_main());
    let dir = tmp.path().join("src/models");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("post.rs"), "// existing").unwrap();
    let plan = plan_scaffold(tmp.path(), "Post", &[], "20260427000000").unwrap();
    let err = plan.execute(Flags::default()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("post.rs"));
}

// ── Soft-delete scaffold generation (issue #689) ──────────────

#[test]
fn scaffold_soft_delete_destroy_handler_marks_deleted_at_not_physical_delete() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                soft_delete: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
            routes.contains("posts::deleted_at.eq(Some(autumn_web::db::SqlDateTime::from(autumn_web::time::ambient_civil_utc())))"),
            "soft-delete destroy must mark deleted_at: {routes}"
        );
    assert!(
        routes.contains("posts::deleted_at.is_null()"),
        "soft-delete destroy must skip already-deleted rows so a repeat delete 404s: {routes}"
    );
    assert!(
        !routes.contains("diesel::delete(posts::table.find(*id))"),
        "soft-delete destroy must not physically delete the row: {routes}"
    );
}

#[test]
fn scaffold_without_soft_delete_destroy_handler_physically_deletes() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("diesel::delete(posts::table.find(*id))"),
        "non-soft-delete destroy must issue a physical delete: {routes}"
    );
    assert!(
        !routes.contains("deleted_at.eq("),
        "non-soft-delete destroy must not mark deleted_at: {routes}"
    );
}

#[test]
fn scaffold_soft_delete_repository_annotation_includes_soft_delete() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                soft_delete: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(
        repo.contains("soft_delete"),
        "repository file must include soft_delete in the #[repository] annotation: {repo}"
    );
}

#[test]
fn scaffold_soft_delete_model_includes_deleted_at_field() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                soft_delete: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("deleted_at"),
        "model struct must include deleted_at field when soft_delete is enabled: {model}"
    );
    // `deleted_at` is set only by destroy. Without `#[default]`, `#[model]`
    // makes it required and `NewPost { .. }` in `create` fails to compile.
    assert!(
        model.contains("#[default]\n    pub deleted_at:"),
        "deleted_at must be #[default] (DB-managed, excluded from NewX/UpdateX): {model}"
    );
    // `RETURNING` rows load into the struct positionally, so field order must
    // match the migration and `schema.rs` (`created_at` last), or Diesel fails
    // with a `CompatibleType` error.
    let deleted_at_pos = model.find("pub deleted_at:").expect("deleted_at field");
    let created_at_pos = model.find("pub created_at:").expect("created_at field");
    assert!(
        deleted_at_pos < created_at_pos,
        "deleted_at must be declared before created_at, matching schema.rs's column order: {model}"
    );

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    let schema_deleted_at_pos = schema.find("deleted_at ->").expect("deleted_at column");
    let schema_created_at_pos = schema.find("created_at ->").expect("created_at column");
    assert!(
        schema_deleted_at_pos < schema_created_at_pos,
        "schema.rs must declare deleted_at before created_at: {schema}"
    );
}

#[test]
fn scaffold_soft_delete_smoke_test_table_includes_deleted_at() {
    // #1023: the smoke test's throwaway CREATE TABLE must match the real
    // migration, including the soft-delete column.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                soft_delete: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let migration = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        migration.contains("deleted_at"),
        "real migration must include deleted_at: {migration}"
    );
    assert!(
        test.contains("deleted_at"),
        "smoke test's throwaway table must match the real migration schema \
             and include deleted_at for a --soft-delete model: {test}"
    );
}

#[test]
fn scaffold_without_soft_delete_does_not_include_soft_delete_annotation() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(
        !repo.contains("soft_delete"),
        "repository without soft_delete must not include soft_delete annotation: {repo}"
    );
}

#[test]
fn execute_writes_zero_js_multipart_attachment_handlers() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "avatar:Attachment".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    // #1236: attachments upload with no JavaScript. `FieldControl::File`
    // renders `<input type="file">` and makes the form `multipart/form-data`.
    assert!(
        routes.contains(".override_field(\"avatar\", autumn_web::form::FieldControl::File)"),
        "{routes}"
    );
    assert!(!routes.contains(".exclude(\"avatar\")"), "{routes}");
    assert!(
        !routes.contains(
            "input type=\"hidden\" name=\"avatar\" value=(changeset.field_value(\"avatar\")"
        ),
        "no hidden presign-key input any more: {routes}"
    );

    // Create/update stream file parts from a `Multipart` body to the blob store.
    assert!(
        routes.contains("mut multipart: autumn_web::extract::Multipart"),
        "{routes}"
    );
    assert!(
        routes.contains(".save_to_blob_store(&*store, key).await?"),
        "{routes}"
    );
    // Match the call, not the name: the header note still mentions
    // `complete_direct_upload()` as an opt-in.
    assert!(
        !routes.contains("complete_direct_upload(&"),
        "default path must not call the presign helper: {routes}"
    );
    assert!(routes.contains("multipart.next_field().await?"), "{routes}");

    // An edit with no new file keeps the stored blob. Cloned, not moved:
    // the unique-violation 422 re-render still shows `current` (#1236).
    assert!(
        routes.contains("new.avatar = avatar_blob.or(current.avatar.clone());"),
        "{routes}"
    );
    assert!(routes.contains("new.avatar = avatar_blob;"), "{routes}");

    // The attachment is not in the form struct; sync `into_new` seeds it to None.
    assert!(routes.contains("pub struct PostForm"));
    assert!(!routes.contains("pub avatar: Option<String>"), "{routes}");
    assert!(!routes.contains("async fn into_new("), "{routes}");
    assert!(routes.contains("fn into_new(form: &PostForm)"), "{routes}");
    assert!(routes.contains("avatar: None,"), "{routes}");

    assert!(routes.contains("ZERO"), "{routes}");
    assert!(routes.contains("save_to_blob_store"), "{routes}");
    assert!(routes.contains("ADVANCED (opt-in)"), "{routes}");
    // Feature auto-enable needs a real `autumn-web` dependency line; the
    // integration test `scaffold_attachment_emits_zero_js_multipart_handlers`
    // covers it.
}

/// The DSL kinds of issue #3405 for one test model.
fn native_control_fields() -> Vec<String> {
    [
        "name:String",
        "opens:time",
        "closes:Option<time>",
        "mobile:phone",
        "fax:Option<tel>",
        "accent:color",
        "price:money",
    ]
    .map(String::from)
    .to_vec()
}

#[test]
fn execute_maps_native_control_kinds_onto_the_form_helpers() {
    // #3405: `time`, `phone`, `color` and `money` render native controls in `form_for`.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Shop",
        &native_control_fields(),
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/shops.rs")).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/shop.rs")).unwrap();
    let migration = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_shops/up.sql"),
    )
    .unwrap();

    for (field, control) in [("mobile", "Tel"), ("fax", "Tel"), ("accent", "Color")] {
        assert!(
            routes.contains(&format!(
                ".override_field(\"{field}\", autumn_web::form::FieldControl::{control})"
            )),
            "{field}: {routes}"
        );
    }
    // The derive maps `civil::Time` to `FieldControl::Time`.
    for field in ["opens", "closes"] {
        assert!(
            !routes.contains(&format!(".override_field(\"{field}\"")),
            "{field}: {routes}"
        );
    }
    assert!(
            routes.contains(
                ".override_field(\"price\", autumn_web::form::FieldControl::Number { step: Some(\"0.01\".into()) })"
            ),
            "{routes}"
        );

    // A required time is a `String` on the form, so the new form does
    // not show the `Default` midnight.
    assert!(routes.contains("    pub opens: String,"), "{routes}");
    assert!(
        routes.contains("form.opens.parse::<autumn_web::time::civil::Time>()"),
        "{routes}"
    );
    assert!(
        routes.contains("    pub closes: Option<autumn_web::time::civil::Time>,"),
        "{routes}"
    );

    assert!(
        model.contains("pub opens: autumn_web::time::civil::Time"),
        "{model}"
    );
    assert!(
        model.contains("pub closes: Option<autumn_web::time::civil::Time>"),
        "{model}"
    );
    assert!(model.contains("pub mobile: String"), "{model}");
    assert!(model.contains("pub fax: Option<String>"), "{model}");
    assert!(model.contains("pub accent: String"), "{model}");
    assert!(
        model.contains("pub price: rust_decimal::Decimal"),
        "{model}"
    );

    assert!(migration.contains("opens TIME NOT NULL"), "{migration}");
    assert!(migration.contains("closes TIME"), "{migration}");
    assert!(!migration.contains("closes TIME NOT NULL"), "{migration}");
    assert!(migration.contains("mobile TEXT NOT NULL"), "{migration}");
    assert!(migration.contains("accent TEXT NOT NULL"), "{migration}");
    assert!(
        migration.contains("price NUMERIC(12,2) NOT NULL"),
        "{migration}"
    );
}

#[test]
fn execute_maps_native_control_kinds_in_the_live_validation_path() {
    // #3405: the `--live-validation` path calls the per-field helpers directly.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Shop",
        &native_control_fields(),
        "20260427000000",
        &ScaffoldOptions {
            live_validation: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/shops.rs")).unwrap();
    for call in [
        "autumn_web::form::required_time_input(&changeset, \"opens\", \"Opens\")",
        "autumn_web::form::time_input(&changeset, \"closes\", \"Closes\")",
        "autumn_web::form::required_tel_input(&changeset, \"mobile\", \"Mobile\")",
        "autumn_web::form::tel_input(&changeset, \"fax\", \"Fax\")",
        "autumn_web::form::color_input(&changeset, \"accent\", \"Accent\")",
        "autumn_web::form::required_number_input(&changeset, \"price\", \"Price\", Some(\"0.01\"))",
    ] {
        assert!(routes.contains(call), "{call}: {routes}");
    }
    // A color input always has a value, so it has no `required_` helper.
    assert!(!routes.contains("required_color_input"), "{routes}");
}

#[test]
fn execute_writes_json_field_textarea_and_parse_on_write() {
    // #1341: JSON fields render as `<textarea>`; the write path parses the
    // text and answers invalid JSON with 400, not 500.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "config:json".into(),
            "settings:Option<jsonb>".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    let migration = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();

    assert!(migration.contains("config JSONB NOT NULL"), "{migration}");
    assert!(migration.contains("settings JSONB"), "{migration}");
    assert!(
        !migration.contains("settings JSONB NOT NULL"),
        "{migration}"
    );

    // A real `<textarea>`, overriding the derived single-line text fallback.
    assert!(
        routes.contains(".override_field(\"config\", autumn_web::form::FieldControl::Textarea)"),
        "{routes}"
    );
    assert!(
        routes.contains(".override_field(\"settings\", autumn_web::form::FieldControl::Textarea)"),
        "{routes}"
    );

    // The form holds strings: a `serde_json::Value` field would wrap the raw
    // urlencoded text as a JSON string instead of parsing it.
    assert!(routes.contains("pub config: String,"), "{routes}");
    assert!(routes.contains("pub settings: Option<String>,"), "{routes}");
    assert!(
        !routes.contains("pub config: serde_json::Value"),
        "{routes}"
    );

    assert!(
        routes.contains("form.config.parse::<serde_json::Value>()"),
        "{routes}"
    );
    assert!(
        routes.contains(
            ".map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"config: {err}\")))?"
        ),
        "{routes}"
    );
    // A blank nullable textarea is `None`, not a 400.
    assert!(
        routes.contains("form.settings.as_deref().filter(|value| !value.trim().is_empty())"),
        "{routes}"
    );
    assert!(
        routes.contains(".map(|value| value.parse::<serde_json::Value>())"),
        "{routes}"
    );

    assert!(model.contains("pub config: serde_json::Value,"), "{model}");
    assert!(
        model.contains("pub settings: Option<serde_json::Value>,"),
        "{model}"
    );
    assert!(schema.contains("config -> Jsonb,"), "{schema}");
    assert!(schema.contains("settings -> Nullable<Jsonb>,"), "{schema}");
}

// ── Typed form-input widgets (issue #1131) ──────────────────────

#[test]
fn execute_writes_checkbox_for_bool_field() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "active:bool".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    // The derived `FormModel` renders bool as a checkbox (#1135).
    assert!(
        !routes.contains("autumn_web::form::checkbox_input(&changeset"),
        "{routes}"
    );
    assert!(
        !routes.contains(".override_field(\"active\""),
        "bool fields need no form_for override: {routes}"
    );
    assert!(
        !routes.contains("input type=\"text\" name=\"active\""),
        "bool field must not render input type=\"text\": {routes}"
    );
    // An unchecked box sends no key, so the field must default or decoding 400s.
    assert!(
        routes.contains("#[serde(default)]\n    pub active: bool,"),
        "{routes}"
    );
}

#[test]
fn execute_writes_select_for_nullable_bool_field() {
    // An unchecked checkbox cannot tell false from null, so `Option<bool>`
    // renders a 3-option select.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "archived:Option<bool>".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        !routes.contains("input type=\"checkbox\" name=\"archived\""),
        "nullable bool must not render a checkbox: {routes}"
    );
    // The derived `FormModel` renders the select (#1135).
    assert!(
        !routes.contains("autumn_web::form::select_input(&changeset"),
        "{routes}"
    );
    // Without `--i18n` only: there the derive's English option labels need
    // an override (see `a_nullable_bool_translates_its_own_options`).
    assert!(
        !routes.contains(".override_field(\"archived\""),
        "nullable bool fields need no form_for override: {routes}"
    );
    assert!(routes.contains("pub archived: Option<bool>,"), "{routes}");
}

#[test]
fn execute_writes_number_input_for_integer_fields() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "views:i64".into(), "rank:i32".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    // The derived `FormModel` renders integers as a number input (#1135).
    assert!(
        !routes.contains("autumn_web::form::required_number_input(&changeset"),
        "{routes}"
    );
    for field in ["views", "rank"] {
        assert!(
            !routes.contains(&format!(".override_field(\"{field}\"")),
            "integer fields need no form_for override: {routes}"
        );
    }
    assert!(
        !routes.contains("input type=\"text\" name=\"views\""),
        "{routes}"
    );
}

#[test]
fn execute_writes_number_input_with_any_step_for_float_fields() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "price:f64".into(),
            "weight:f32".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    // The derived `FormModel` renders floats as a free-step number input (#1135).
    assert!(
        !routes.contains("autumn_web::form::required_number_input(&changeset"),
        "{routes}"
    );
    for field in ["price", "weight"] {
        assert!(
            !routes.contains(&format!(".override_field(\"{field}\"")),
            "float fields need no form_for override: {routes}"
        );
    }
}

#[test]
fn execute_writes_number_input_reads_value_from_changeset() {
    // A required number is a `String` on the form: `f64::default()` would
    // prefill the new form with `0`. `into_new` parses it; a bad value is a 400.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "price:f64".into(),
            "weight:Option<f32>".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("pub price: String,"), "{routes}");
    assert!(
            routes.contains(
                "price: form.price.parse::<f64>()\n        .map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"price: {err}\")))?,"
            ),
            "{routes}"
        );
    assert!(
        routes.contains("price: row.price.to_string(),"),
        "the edit-form seed copies the float from the row: {routes}"
    );
    // A nullable float stays `Option<f32>`: `None` is already blank.
    assert!(routes.contains("pub weight: Option<f32>,"), "{routes}");
}

#[test]
fn execute_writes_required_references_field_as_string_on_form() {
    // A required foreign key is a `String` on the form like other required
    // integers: `i64::default()` would prefill `0`, a likely invalid key.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["body:String".into(), "post:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/comments.rs")).unwrap();
    assert!(routes.contains("pub post_id: String,"), "{routes}");
    assert!(
            routes.contains(
                "post_id: form.post_id.parse::<i64>()\n        .map_err(|err| autumn_web::AutumnError::bad_request_msg(format!(\"post_id: {err}\")))?,"
            ),
            "{routes}"
        );
    assert!(
        routes.contains("post_id: row.post_id.to_string(),"),
        "{routes}"
    );
}

#[test]
fn execute_writes_required_bytea_field_as_string_on_form() {
    // `Vec<u8>` cannot deserialize from one url-encoded value, so the form
    // carries a `String` of `\x` + hex (#2330): lossless, unlike UTF-8.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "payload:Bytea".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("pub payload: String,"), "{routes}");
    assert!(
        routes.contains("payload: bytea_from_hex(&form.payload).map_err("),
        "{routes}"
    );
    assert!(
        routes.contains("payload: bytea_to_hex(&row.payload),"),
        "{routes}"
    );
    assert!(!routes.contains("into_bytes()"), "{routes}");
}

#[test]
fn execute_writes_nullable_bytea_field_as_option_string_on_form() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "payload:Option<Bytea>".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("pub payload: Option<String>,"), "{routes}");
    assert!(
            routes.contains(
                "payload: form.payload.as_deref().filter(|value| !value.trim().is_empty()).map(bytea_from_hex).transpose()"
            ),
            "{routes}"
        );
    assert!(
        routes.contains("payload: row.payload.as_deref().map(bytea_to_hex),"),
        "{routes}"
    );
}

#[test]
fn bytea_helpers_are_emitted_only_where_used() {
    // An unused `fn` is a `dead_code` warning in the generated app.
    let routes_for = |cols: &[&str]| {
        let tmp = project_with_main(default_main());
        let cols: Vec<String> = cols.iter().map(|c| (*c).to_owned()).collect();
        plan_scaffold(tmp.path(), "Post", &cols, "20260427000000")
            .unwrap()
            .execute(Flags::default())
            .unwrap();
        fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap()
    };
    let none = routes_for(&["title:String"]);
    assert!(!none.contains("fn bytea_to_hex("), "{none}");
    assert!(!none.contains("fn bytea_from_hex("), "{none}");

    let used = routes_for(&["title:String", "payload:Bytea"]);
    assert!(used.contains("fn bytea_to_hex("), "{used}");
    assert!(used.contains("fn bytea_from_hex("), "{used}");
}

#[test]
fn the_bytea_hex_helpers_round_trip_non_utf8_bytes() {
    // Compile the emitted helpers and run them. Use bytes that are not
    // valid UTF-8. A UTF-8-safe fixture also passes with the lossy code.
    let program = format!(
        "{BYTEA_HEX_TO_FN}\n{BYTEA_HEX_FROM_FN}\n\
             fn main() {{\n\
                 let raw: &[u8] = &[0xFF, 0xFE, 0x00, 0xC0, 0x80, 0xED, 0xA0, 0x80, 0x41];\n\
                 let text = bytea_to_hex(raw);\n\
                 assert_eq!(text, \"\\\\xfffe00c080eda08041\");\n\
                 assert_eq!(bytea_from_hex(&text).unwrap(), raw);\n\
                 assert_eq!(bytea_from_hex(\"\\\\xFFFE\").unwrap(), [0xFF, 0xFE]);\n\
                 assert_eq!(bytea_from_hex(\" \\\\x00ff \").unwrap(), [0x00, 0xFF]);\n\
                 assert_eq!(bytea_from_hex(\"\\\\x\").unwrap(), Vec::<u8>::new());\n\
                 assert_eq!(bytea_to_hex(&[]), \"\\\\x\");\n\
                 assert_eq!(bytea_from_hex(\"  \").unwrap(), Vec::<u8>::new());\n\
                 for bad in [\"00ff\", \"\\\\x0\", \"\\\\xzz\", \"\\\\x+f\", \"\\\\xé0\", \"\\\\x0é\", \"0x00\"] {{\n\
                     assert!(bytea_from_hex(bad).is_err(), \"{{bad:?}} must be rejected\");\n\
                 }}\n\
             }}\n"
    );
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hex.rs");
    let bin = dir
        .path()
        .join("hex_bin")
        .with_extension(std::env::consts::EXE_EXTENSION);
    fs::write(&src, program).unwrap();
    let build = std::process::Command::new("rustc")
        .args(["--edition", "2021", "-D", "warnings", "-o"])
        .arg(&bin)
        .arg(&src)
        .output()
        .expect("rustc must be on PATH");
    assert!(
        build.status.success(),
        "helpers must compile warning-free:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = std::process::Command::new(&bin).output().unwrap();
    assert!(
        run.status.success(),
        "helper round trip failed:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn execute_writes_number_input_value_on_edit_form() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "views:i64".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("views: row.views.to_string(),"), "{routes}");
}

#[test]
fn execute_writes_datetime_local_input_for_naive_datetime_field() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "published_at:NaiveDateTime".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    // The derived `FormModel` renders a datetime-local input (#1135).
    assert!(
        !routes.contains("autumn_web::form::required_datetime_input(&changeset"),
        "{routes}"
    );
    assert!(
        !routes.contains(".override_field(\"published_at\""),
        "datetime fields need no form_for override: {routes}"
    );
    assert!(
        !routes.contains("input type=\"text\" name=\"published_at\""),
        "{routes}"
    );
    assert!(routes.contains("pub published_at: String,"), "{routes}");
    assert!(
        routes.contains("published_at: parse_local_datetime(&form.published_at)?,"),
        "{routes}"
    );
    // Keep fractional seconds: update writes every column back, so a no-op
    // resubmit would otherwise truncate the stored value.
    assert!(
        routes.contains(
            "published_at: row.published_at.strftime(\"%Y-%m-%dT%H:%M:%S%.f\").to_string(),"
        ),
        "{routes}"
    );
    // Only a `DateTime` (`Timestamp`) column needs the UTC helper.
    assert!(!routes.contains("fn parse_utc_datetime("), "{routes}");
}

#[test]
fn execute_writes_datetime_local_input_for_tz_datetime_field() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "scheduled_at:DateTime".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        !routes.contains(".override_field(\"scheduled_at\""),
        "{routes}"
    );
    assert!(routes.contains("pub scheduled_at: String,"), "{routes}");
    assert!(
        routes.contains("scheduled_at: parse_utc_datetime(&form.scheduled_at)?,"),
        "{routes}"
    );
    // The stored instant is shown back as its UTC wall clock.
    assert!(
            routes.contains(
                "scheduled_at: autumn_web::time::tz::TimeZone::UTC.to_datetime(row.scheduled_at).strftime(\"%Y-%m-%dT%H:%M:%S%.f\").to_string(),"
            ),
            "{routes}"
        );
    assert!(routes.contains("fn parse_utc_datetime("), "{routes}");
    assert!(routes.contains(".to_timestamp(local)"), "{routes}");
}

#[test]
fn execute_writes_datetime_local_input_for_nullable_datetime_field() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "published_at:Option<NaiveDateTime>".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("pub published_at: Option<String>,"),
        "{routes}"
    );
    assert!(
        routes.contains("form.published_at.as_deref().filter(|value| !value.is_empty())"),
        "{routes}"
    );
    assert!(
        !routes.contains("fn deserialize_option_naive_datetime_local"),
        "{routes}"
    );
}

#[test]
fn execute_writes_text_input_only_for_genuine_string_fields() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "body:Text".into(),
            "active:bool".into(),
            "views:i64".into(),
            "published_at:NaiveDateTime".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    // The derived `FormModel` picks each control (#1135), so plain kinds need
    // no per-field helper or override.
    assert!(routes.contains("fn post_form_for("), "{routes}");
    for helper in [
        "text_input",
        "required_text_input",
        "checkbox_input",
        "required_number_input",
        "required_datetime_input",
    ] {
        assert!(
            !routes.contains(&format!("autumn_web::form::{helper}(&changeset")),
            "no per-field {helper} lines may remain: {routes}"
        );
    }
    assert!(!routes.contains(".override_field("), "{routes}");
    assert!(
        !routes.contains("input type=\"text\" name=\"active\""),
        "{routes}"
    );
    assert!(
        !routes.contains("input type=\"text\" name=\"views\""),
        "{routes}"
    );
    assert!(
        !routes.contains("input type=\"text\" name=\"published_at\""),
        "{routes}"
    );
}

#[test]
fn plan_scaffold_api_only_skips_html() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
    let paths: Vec<String> = plan
        .actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(&plan.project_root)
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect();
    assert!(!paths.iter().any(|p| p.contains("src/routes/posts.rs")));
    assert!(!paths.iter().any(|p| p.contains("src/routes/mod.rs")));
}

#[test]
fn plan_scaffold_api_only_mounts_all_five_json_endpoints() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(main.contains("repositories::post::post_api_create"));
    assert!(main.contains("repositories::post::post_api_update"));
    assert!(main.contains("repositories::post::post_api_delete"));
    assert!(main.contains("repositories::post::post_api_list"));
    assert!(main.contains("repositories::post::post_api_get"));
    assert!(!main.contains("routes::posts::index"));
}

// ── sharding tests ─────────────────────────────────────────────────────

fn sharded_options_with_key(key: &str) -> ScaffoldOptions {
    ScaffoldOptions {
        model: ModelOptions {
            sharded: true,
            shard_key: Some(key.into()),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn resolves_shard_key_explicit_field() {
    let fields = parse_fields(&["tenant_id:i64".into(), "name:String".into()]).unwrap();
    let opts = ModelOptions {
        sharded: true,
        shard_key: Some("tenant_id".into()),
        ..Default::default()
    };
    let key = resolve_shard_key(&fields, &opts).unwrap();
    assert_eq!(key, Some("tenant_id".to_owned()));
}

#[test]
fn resolves_shard_key_explicit_id() {
    let fields = parse_fields(&["name:String".into()]).unwrap();
    let opts = ModelOptions {
        sharded: true,
        shard_key: Some("id".into()),
        ..Default::default()
    };
    let key = resolve_shard_key(&fields, &opts).unwrap();
    assert_eq!(key, Some("id".to_owned()));
}

#[test]
fn resolves_shard_key_invalid_field_errors() {
    let fields = parse_fields(&["name:String".into()]).unwrap();
    let opts = ModelOptions {
        sharded: true,
        shard_key: Some("bogus".into()),
        ..Default::default()
    };
    assert!(
        resolve_shard_key(&fields, &opts).is_err(),
        "unknown shard_key field must return an error"
    );
}

#[test]
fn resolves_shard_key_defaults_to_tenant_id_when_present() {
    let fields = parse_fields(&["tenant_id:i64".into(), "name:String".into()]).unwrap();
    let opts = ModelOptions {
        sharded: true,
        shard_key: None,
        ..Default::default()
    };
    let key = resolve_shard_key(&fields, &opts).unwrap();
    assert_eq!(key, Some("tenant_id".to_owned()));
}

#[test]
fn resolves_shard_key_defaults_to_id_when_no_tenant_id() {
    let fields = parse_fields(&["name:String".into()]).unwrap();
    let opts = ModelOptions {
        sharded: true,
        shard_key: None,
        ..Default::default()
    };
    let key = resolve_shard_key(&fields, &opts).unwrap();
    assert_eq!(key, Some("id".to_owned()));
}

#[test]
fn resolves_shard_key_none_when_not_sharded() {
    let fields = parse_fields(&["tenant_id:i64".into()]).unwrap();
    let opts = ModelOptions {
        sharded: false,
        shard_key: None,
        ..Default::default()
    };
    let key = resolve_shard_key(&fields, &opts).unwrap();
    assert!(key.is_none());
}

#[test]
fn routes_use_sharded_db_when_sharded() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Account",
        &["tenant_id:i64".into(), "name:String".into()],
        "20260427000000",
        &sharded_options_with_key("tenant_id"),
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/accounts.rs")).unwrap();
    assert!(
        routes.contains("use autumn_web::sharding::ShardedDb;"),
        "sharded routes must import ShardedDb from autumn_web::sharding: {routes}"
    );
    assert!(
        !routes.contains("mut db: Db"),
        "sharded routes must not use Db extractor: {routes}"
    );
    assert!(
        routes.contains("mut db: ShardedDb"),
        "sharded routes must use ShardedDb in handler signatures: {routes}"
    );
    assert!(
        routes.contains("from_shard(&db)"),
        "sharded index handler must call from_shard(&db): {routes}"
    );
}

/// `generate scaffold --sharded` on a `SQLite` app is rejected via the
/// shared `plan_model_with_options` gate (issue #1614 AC #4) — sharding is
/// permanently Postgres-only, so scaffold must refuse it the same way the
/// model generator does. Proves one gate covers both entry points.
#[test]
fn scaffold_sharded_on_sqlite_app_is_rejected_as_postgres_only() {
    temp_env::with_vars(
        [
            ("AUTUMN_DATABASE__PRIMARY_URL", None::<&str>),
            ("AUTUMN_DATABASE__URL", None::<&str>),
            ("DATABASE_URL", None::<&str>),
        ],
        || {
            let tmp = project_with_main(default_main());
            fs::write(
                tmp.path().join("autumn.toml"),
                "[database]\nprimary_url = \"sqlite://app.db\"\n",
            )
            .unwrap();
            let err = plan_scaffold_with_options(
                tmp.path(),
                "Account",
                &["tenant_id:i64".into(), "name:String".into()],
                "20260427000000",
                &sharded_options_with_key("tenant_id"),
            )
            .unwrap_err();
            let msg = err.to_string();
            assert!(
                matches!(err, GenerateError::Config(_)),
                "expected Config error, got: {err:?}"
            );
            assert!(
                msg.contains("Postgres") && msg.contains("--sharded"),
                "scaffold --sharded on SQLite must be rejected as Postgres-only: {msg}"
            );
        },
    );
}

/// Plan a scaffold for a `SQLite` app and return the smoke test source.
fn sqlite_smoke_test(args: &[&str], api: bool) -> (Vec<String>, String) {
    let mut out = (Vec::new(), String::new());
    temp_env::with_vars(
        [
            ("AUTUMN_DATABASE__PRIMARY_URL", None::<&str>),
            ("AUTUMN_DATABASE__URL", None::<&str>),
            ("DATABASE_URL", None::<&str>),
        ],
        || {
            let tmp = project_with_main(default_main());
            fs::write(
                tmp.path().join("autumn.toml"),
                "[database]\nprimary_url = \"sqlite://app.db\"\n",
            )
            .unwrap();
            let fields: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            let options = ScaffoldOptions {
                api,
                ..Default::default()
            };
            let plan =
                plan_scaffold_with_options(tmp.path(), "Post", &fields, "20260427000000", &options)
                    .unwrap();
            let test = plan
                .actions
                .iter()
                .find_map(|a| match a {
                    Action::Create { path, contents } if path.ends_with("tests/post.rs") => {
                        Some(contents.clone())
                    }
                    _ => None,
                })
                .expect("smoke test is planned");
            out = (plan.warnings, test);
        },
    );
    out
}

/// A `SQLite` scaffold has a `SQLite`-native smoke test (issue #2555). It
/// needs no Docker, so it is not `#[ignore]`d, and the generator no longer
/// warns that `cargo test` cannot compile.
#[test]
fn sqlite_scaffold_smoke_test_is_native() {
    let (warnings, test) = sqlite_smoke_test(&["title:String"], false);
    assert!(
        !warnings.iter().any(|w| w.contains("TestDb")),
        "no TestDb warning on SQLite: {warnings:?}"
    );
    assert!(!test.contains("TRUNCATE"), "{test}");
    assert!(!test.contains("#[ignore"), "{test}");
    assert!(!test.contains("Docker"), "{test}");
    assert!(!test.contains("Postgres"), "{test}");
    assert!(!test.contains("BIGSERIAL"), "{test}");
    assert!(test.contains("INTEGER PRIMARY KEY AUTOINCREMENT"), "{test}");
}

/// Each `SQLite` smoke test gets its own empty database. The tests are not
/// `#[ignore]`d, so they run in parallel in one binary.
#[test]
fn sqlite_scaffold_smoke_tests_each_get_their_own_database() {
    let (_, test) = sqlite_smoke_test(
        &["name:String:unique", "status:enum{draft,published}"],
        false,
    );
    assert_each_db_test_is_isolated(&test);
}

/// Every database test in `test` gets an empty isolated database, and no
/// test uses a shared or per-container database.
fn assert_each_db_test_is_isolated(test: &str) {
    let tests = test.matches("#[tokio::test]").count();
    let isolated = test
        .matches("let db = TestDb::isolated(&[]).await;")
        .count();
    assert!(isolated > 0, "{test}");
    assert_eq!(
        isolated,
        test.matches("let db = TestDb::").count(),
        "every database test is isolated:\n{test}"
    );
    assert!(isolated <= tests, "{test}");
    assert!(!test.contains("TestDb::shared()"), "{test}");
    assert!(!test.contains("TestDb::new()"), "{test}");
    assert!(!test.contains("IF NOT EXISTS idx_"), "{test}");
}

/// A Postgres scaffold with every smoke section gets one empty isolated
/// database per test. Its own table and indexes match the migration.
#[test]
fn postgres_scaffold_smoke_tests_each_get_their_own_database() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "title:String:unique".into(),
            "status:enum{draft,published}".into(),
            "author:references".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                indexes: vec!["title".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert_each_db_test_is_isolated(&test);
    assert!(!test.contains("CREATE TABLE IF NOT EXISTS posts"), "{test}");
    assert!(!test.contains("TRUNCATE"), "{test}");
    // Rows from the database-level check go before the HTTP check runs.
    let http = test.find(".assert_status(200)").expect("HTTP check");
    let dup = test
        .find("a duplicate title must violate")
        .expect("DB check");
    let reset = test[dup..http].find("db.reset_table(\"posts\").await;");
    assert!(reset.is_some(), "{test}");
}

/// Every Postgres-only construct in the smoke SQL has a `SQLite` form.
#[test]
fn sqlite_scaffold_smoke_sql_has_no_postgres_syntax() {
    let (_, test) = sqlite_smoke_test(
        &[
            "title:String:unique",
            "owner:Uuid",
            "at:DateTime",
            "blob:Bytea",
            "payload:json",
            "ratio:f64",
            "status:enum{draft,published}",
        ],
        false,
    );
    for banned in [
        "::jsonb",
        "::uuid",
        "::bytea",
        "::timestamp",
        "::double",
        "::interval",
        "NOW()",
        "gen_random_uuid",
        "generate_series",
        "BIGSERIAL",
        "TRUNCATE",
    ] {
        assert!(
            !test.contains(banned),
            "`{banned}` in SQLite smoke test:\n{test}"
        );
    }
    assert!(test.contains("rejects_duplicate_title"), "{test}");
    assert!(test.contains("rejects_out_of_set_status"), "{test}");
    assert!(test.contains("a real SQLite unique_violation"), "{test}");
}

/// The `--api` smoke test seeds rows with a recursive CTE on `SQLite`.
#[test]
fn sqlite_api_scaffold_smoke_test_seeds_with_a_recursive_cte() {
    let (_, test) = sqlite_smoke_test(&["title:String"], true);
    assert!(test.contains("WITH RECURSIVE g(g)"), "{test}");
    assert!(test.contains("CAST(id AS TEXT)"), "{test}");
    assert!(!test.contains("id::text"), "{test}");
    assert!(!test.contains("#[ignore"), "{test}");
}

/// Postgres keeps its Docker-gated smoke test.
#[test]
fn postgres_scaffold_smoke_test_stays_ignored() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    let test = plan
        .actions
        .iter()
        .find_map(|a| match a {
            Action::Create { path, contents } if path.ends_with("tests/post.rs") => {
                Some(contents.clone())
            }
            _ => None,
        })
        .expect("smoke test is planned");
    assert!(test.contains("#[ignore = \"requires Docker"), "{test}");
    assert_each_db_test_is_isolated(&test);
    assert!(!test.contains("TRUNCATE"), "{test}");
    assert!(test.contains("BIGSERIAL PRIMARY KEY"), "{test}");
}

#[test]
fn routes_use_db_when_not_sharded() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("mut db: Db"),
        "non-sharded routes must still use Db"
    );
    assert!(
        !routes.contains("ShardedDb"),
        "non-sharded routes must not reference ShardedDb"
    );
}

#[test]
fn repository_notes_sharded() {
    let rendered = render_repository_file(
        "Account",
        "account",
        &[],
        false,
        false,
        true,
        false,
        false,
        None,
        None,
    );
    assert!(
        rendered.contains("shard-aware"),
        "sharded repository doc must mention shard-aware: {rendered}"
    );
    assert!(
        rendered.contains("from_shard"),
        "sharded repository doc must mention from_shard: {rendered}"
    );
}

#[test]
fn repository_notes_api_sharded_caveat() {
    let rendered = render_repository_file(
        "Account",
        "account",
        &[],
        false,
        true,
        true,
        false,
        false,
        None,
        None,
    );
    assert!(
        rendered.contains("control pool"),
        "sharded api repository doc must note control pool: {rendered}"
    );
}

#[test]
fn repository_no_sharded_note_when_not_sharded() {
    let rendered = render_repository_file(
        "Post",
        "post",
        &[],
        false,
        false,
        false,
        false,
        false,
        None,
        None,
    );
    assert!(
        !rendered.contains("shard-aware"),
        "non-sharded repository must not mention shard-aware: {rendered}"
    );
}

#[test]
fn plan_scaffold_api_only_emits_json_smoke_test() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "published:bool".into()],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let test_file = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(test_file.contains("/api/posts"));
    assert!(
        test_file.contains("autumn_web::test::{TestApp, TestClient, TestDb}"),
        "api smoke test must use the in-process harness: {test_file}"
    );
    assert!(!test_file.contains("TcpStream"));
    assert!(!test_file.contains("AUTUMN_TEST_BASE_URL"));
    assert!(
        test_file.contains("#[ignore = \"requires Docker"),
        "DB-backed api smoke test must be explicitly ignored with a reason: {test_file}"
    );
    assert!(!test_file.contains("contains(\"Posts\")"));
    // `DEFAULT VALUES` cannot satisfy the `NOT NULL` title column, so the
    // seed uses `generate_series`.
    assert!(
        test_file.contains("FROM generate_series(1, 25) AS g"),
        "required-column seed must use generate_series: {test_file}"
    );
    assert!(
        !test_file.contains("INSERT INTO posts DEFAULT VALUES"),
        "required-column seed must not fall back to DEFAULT VALUES: {test_file}"
    );
}

#[test]
fn plan_scaffold_api_only_seeds_default_rows_when_no_required_columns() {
    // With no required column there is nothing to select. A targetless
    // `INSERT INTO t SELECT FROM generate_series` is invalid Postgres (column
    // count mismatch), so the seed issues 25 `DEFAULT VALUES` inserts.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Widget",
        &["label:Option<String>".into()],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let test_file = fs::read_to_string(tmp.path().join("tests/widget.rs")).unwrap();
    assert!(test_file.contains("/api/widgets"));
    assert!(
        !test_file.contains("SELECT FROM generate_series"),
        "must not emit the invalid targetless generate_series seed: {test_file}"
    );
    assert!(
        !test_file.contains("generate_series"),
        "no-required-column seed must not use generate_series at all: {test_file}"
    );
    assert_eq!(
        test_file
            .matches("db.execute_sql(\"INSERT INTO widgets DEFAULT VALUES;\").await;")
            .count(),
        25,
        "expected 25 DEFAULT VALUES inserts (one per row): {test_file}"
    );
    // 25 rows at page size 2.
    assert!(test_file.contains("total_elements\"], 25"));
    assert!(test_file.contains("total_pages\"], 13"));
}

// ── data_table scaffold integration ────────────────────────────────

#[test]
fn index_uses_data_table_not_ul() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "body:Text".into(),
            "published:bool".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("data_table("), "{routes}");
    assert!(routes.contains("DataTableConfig::new("), "{routes}");
    assert!(routes.contains("Column::new(\"Title\""), "{routes}");
    assert!(
        !routes.contains("ul id=\"posts-list\""),
        "still uses ul: {routes}"
    );
}

/// Issue #1319 AC4: with `--searchable` omitted, threading an empty
/// `searchable` set through the generator produces output byte-for-byte
/// identical to today's default scaffold (the flag is purely additive).
#[test]
fn searchable_omitted_is_byte_identical_to_default() {
    let fields = ["title:String".to_string(), "body:Text".to_string()];

    let tmp_default = project_with_main(default_main());
    plan_scaffold(tmp_default.path(), "Post", &fields, "20260427000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();

    let tmp_empty = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp_empty.path(),
        "Post",
        &fields,
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: Vec::new(),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    for rel in [
        "src/routes/posts.rs",
        "src/models/post.rs",
        "src/repositories/post.rs",
        "migrations/20260427000000_create_posts/up.sql",
        "migrations/20260427000000_create_posts/down.sql",
        "src/main.rs",
    ] {
        let a = fs::read_to_string(tmp_default.path().join(rel)).unwrap();
        let b = fs::read_to_string(tmp_empty.path().join(rel)).unwrap();
        assert_eq!(a, b, "empty --searchable must not change `{rel}`");
        assert!(
            !b.contains("searchable")
                && !b.contains("active_search")
                && !b.contains("search_vector"),
            "non-searchable `{rel}` must carry no FTS artifacts:\n{b}"
        );
    }
}

/// Issue #1319 AC5: naming a non-text field in `--searchable` fails
/// generation with a clear, field-naming error rather than emitting a model
/// that won't compile.
#[test]
fn searchable_non_text_field_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "views:i64".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["views".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(err, GenerateError::Config(_)),
        "expected Config error, got: {err:?}"
    );
    assert!(
        msg.contains("views") && (msg.contains("text") || msg.contains("String")),
        "error must name the offending field and mention text-only: {msg}"
    );
}

/// Issue #1319: a `--searchable` scaffold with a uuid primary key is
/// rejected before any files are written. The scaffold command already gates
/// off ALL uuid primary keys (the `#[repository]` REST API is i64-only), so
/// this combination surfaces that broader gate; a metadata-layer guard in
/// `parse_model_metadata` (see `model.rs`) is the defense-in-depth backstop
/// specific to the FTS `search_page` i64 hardcoding.
#[test]
fn searchable_with_uuid_primary_key_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                id_type: IdType::Uuid,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, GenerateError::Config(_)),
        "expected Config error, got: {err:?}"
    );
    assert!(
        err.to_string().to_lowercase().contains("uuid"),
        "error must name uuid as unsupported: {err}"
    );
    assert!(
        !tmp.path().join("src/models/post.rs").exists()
            && !tmp.path().join("src/repositories/post.rs").exists(),
        "rejected uuid+searchable scaffold must not write any files"
    );
}

/// Issue #1841: `--searchable` on a standard owner-scoped model is now
/// ALLOWED (was rejected pre-#1841). The repository macro carries the
/// `owner = <col>` attr so it emits owner-filtered `list_scoped` /
/// `search_page_scoped`, and the generated index + `/search` handlers call
/// ONLY those scoped methods — never the unscoped `page`/`search_page` — so
/// no cross-user leak. This test asserts that safe wiring is emitted.
#[test]
fn searchable_with_owner_scoped_model_emits_scoped_wiring() {
    let tmp = project_with_main(default_main());
    // `user_id` is an owner column, so the default policy owner-scopes the index.
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "user_id:i64".into(),
            "title:String".into(),
            "body:Text".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .expect("standard owner-scoped + searchable must be allowed (#1841)");
    plan.execute(Flags::default()).unwrap();

    // `owner = user_id` makes the macro generate the scoped methods.
    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(
        repo.contains(", owner = user_id"),
        "owner-scoped repository must carry `owner = user_id` on the attr: {repo}"
    );
    // `owner = ...` alone does not gate the `api = "..."` CRUD routes; the
    // generated policy must be wired in too.
    assert!(
        repo.contains(", policy = PostPolicy)")
            && repo.contains("use crate::policies::post::PostPolicy;"),
        "owner-scoped repository must also carry `policy = ...` or it no longer compiles: {repo}"
    );

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("repo.search_page_scoped(owner_id, q, &page_req)"),
        "owner-scoped /search must call search_page_scoped: {routes}"
    );
    assert!(
        routes.contains("repo.list_scoped(owner_id, &list_query, &page_req)"),
        "owner-scoped index/search must call list_scoped: {routes}"
    );
    // #1854: the owner-scoped index keeps sort/filter.
    assert!(
        routes.contains(".active_sort(list_query.sort().unwrap_or_default())"),
        "owner-scoped standard index must render the sort/filter data_table: {routes}"
    );
    assert!(
        routes.contains("active_search_input"),
        "owner-scoped searchable index must render the search box: {routes}"
    );
}

/// Issue #1841 security invariant: the owner-scoped `/search` and index
/// branches must NEVER call the unscoped repository methods, or they would
/// re-open the pre-#1841 cross-user leak. This is the regression guard: the
/// `search`/`index` handler bodies must not contain a bare
/// `repo.search_page(`/`repo.page(` call.
#[test]
fn owner_scoped_searchable_never_calls_unscoped_repo_methods() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "user_id:i64".into(),
            "title:String".into(),
            "body:Text".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        !routes.contains("repo.search_page(") && !routes.contains("repo.page("),
        "owner-scoped searchable routes must NEVER call the unscoped \
             repo.search_page(/repo.page( (cross-user leak): {routes}"
    );
}

/// The owner-scoped guard is scoped to owner scoping: `--no-policy` opts out
/// of the secured index, so `--searchable` with an owner column is allowed
/// (index and search are both unscoped — consistent, no leak relative to the
/// list view).
#[test]
fn searchable_with_owner_column_but_no_policy_is_allowed() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "user_id:i64".into(),
            "title:String".into(),
            "body:Text".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                ..Default::default()
            },
            no_policy: true,
            ..Default::default()
        },
    );
    assert!(
        plan.is_ok(),
        "--searchable + owner column + --no-policy must be allowed: {plan:?}"
    );
}

/// Issue #1319 AC5: naming a field that does not exist in `--searchable`
/// fails generation with a clear error.
#[test]
fn searchable_unknown_field_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["nope".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, GenerateError::Config(_)),
        "expected Config error, got: {err:?}"
    );
    assert!(
        err.to_string().contains("nope"),
        "must name the field: {err}"
    );
}

/// Issue #1319 AC1/AC3/AC6: a `--searchable` scaffold wires the model,
/// repository, migration, and index/search route coherently.
#[test]
fn searchable_scaffold_wires_model_repo_and_index() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("#[searchable(language = \"english\")]"),
        "model must opt into search: {model}"
    );
    assert!(
        model.contains("#[searchable(weight = \"A\")]")
            && model.contains("#[searchable(weight = \"B\")]"),
        "each named text field must be weighted: {model}"
    );

    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(
        repo.contains("api = \"/api/posts\", searchable)"),
        "repository must carry `searchable`: {repo}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("search_vector tsvector") && up.contains("USING gin(search_vector)"),
        "migration must add the generated column + GIN index: {up}"
    );

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    // Input-only: the composite `active_search` renders its own results
    // container, which would duplicate the id.
    assert!(
        routes.contains("active_search_input(\"post-search\"")
            && !routes.contains("widgets::active_search(\"post-search\"")
            && routes.contains("\"/posts/search\", \"#posts-search-results\""),
        "index must render the input-only search box wired to the results route: {routes}"
    );
    // The results target renders the initial list server-side, so no
    // `.initial_load()` round-trip or `<noscript>` fallback is needed.
    assert!(
        routes.contains("div id=\"posts-search-results\"")
            && !routes.contains(".initial_load(")
            && !routes.contains("noscript"),
        "index must render the results container server-side without initial_load/noscript: {routes}"
    );
    let index_fn = routes
        .split("pub async fn index(")
        .nth(1)
        .and_then(|s| s.split("pub async fn ").next())
        .expect("an index handler must be emitted");
    assert_eq!(
        index_fn.matches("id=\"posts-search-results\"").count(),
        1,
        "the index page must render the results container exactly once: {index_fn}"
    );
    assert!(
        routes.contains("pub async fn search(")
            && routes.contains("repo.search_page(q, &page_req)"),
        "a search results handler must call search_page: {routes}"
    );
    // The pager keeps the query string so `q` survives pagination.
    assert!(
        routes.contains("PagerOptions::new(\"/posts/search\").query(pager_query)"),
        "search pager must preserve the query string across pages: {routes}"
    );
    assert!(
        routes.contains("repo.page(&page_req).await?"),
        "empty q must fall back to page(): {routes}"
    );

    let main_rs = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        main_rs.contains("routes::posts::search"),
        "search route must be registered in main.rs: {main_rs}"
    );
}

/// Issue #1319: `search_vector` is a stored generated column, so it must NOT
/// leak into `schema.rs` or the model struct (the macro loads rows by id).
#[test]
fn searchable_column_is_not_in_schema_or_struct() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        !schema.contains("search_vector"),
        "search_vector must not be in schema.rs: {schema}"
    );
    assert!(
        !model.contains("pub search_vector"),
        "search_vector must not be a struct field: {model}"
    );
}

/// Issue #1319: the search box is gated off for `--live` variants (the SSE
/// `<ul>` OOB contract differs), but the model/repository/migration still
/// receive `searchable`.
#[test]
fn searchable_search_box_gated_off_for_live() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                ..Default::default()
            },
            live: true,
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        !routes.contains("active_search(")
            && !routes.contains("active_search_input(")
            && !routes.contains("pub async fn search("),
        "live variant must not emit a search box: {routes}"
    );
    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(
        repo.contains(", searchable)"),
        "live repo must still carry searchable: {repo}"
    );
}

#[test]
fn kind_is_sortable_excludes_blobs_and_enums() {
    // #1126: only kinds the model macro can sort get a `.sortable(..)` header;
    // any other would be a dead link.
    assert!(kind_is_sortable(FieldKind::String));
    assert!(kind_is_sortable(FieldKind::Text));
    assert!(kind_is_sortable(FieldKind::I32));
    assert!(kind_is_sortable(FieldKind::I64));
    assert!(kind_is_sortable(FieldKind::Bool));
    assert!(kind_is_sortable(FieldKind::F64));
    assert!(kind_is_sortable(FieldKind::Uuid));
    assert!(kind_is_sortable(FieldKind::DateTime));
    assert!(kind_is_sortable(FieldKind::References));
    assert!(kind_is_sortable(FieldKind::Decimal {
        precision: 12,
        scale: 2
    }));
    assert!(!kind_is_sortable(FieldKind::Bytea));
    assert!(!kind_is_sortable(FieldKind::Attachment));
    assert!(!kind_is_sortable(FieldKind::Enum));
    // `serde_json::Value` is not in the `#[model]` orderable allowlist (#1341).
    assert!(!kind_is_sortable(FieldKind::Json));
}

/// A bare `Field` for the `csv_value_expr` table below.
fn csv_test_field(name: &str, kind: FieldKind, nullable: bool) -> Field {
    Field {
        name: name.to_string(),
        kind,
        nullable,
        variants: Vec::new(),
        unique: false,
        constraints: FieldConstraints::default(),
        state_machine: None,
    }
}

#[test]
fn csv_value_expr_never_stringifies_an_option_as_none() {
    // #1315: a nullable column exports as an empty cell, never the literal `None`.
    //
    // `csv_value_expr` ends in catch-all arms, so a new `FieldKind` would pass
    // untested. Add each new kind to this list.
    for kind in [
        FieldKind::String,
        FieldKind::Text,
        FieldKind::RichText,
        FieldKind::Slug,
        FieldKind::I32,
        FieldKind::I64,
        FieldKind::Bool,
        FieldKind::F32,
        FieldKind::F64,
        FieldKind::Uuid,
        FieldKind::NaiveDateTime,
        FieldKind::DateTime,
        FieldKind::Bytea,
        FieldKind::Attachment,
        FieldKind::References,
        FieldKind::Enum,
        FieldKind::Decimal {
            precision: 10,
            scale: 2,
        },
    ] {
        let expr = csv_value_expr(&csv_test_field("col", kind, true));
        // Text kinds wrap the value in `csv_text_cell(...)`; strip it first.
        let unwrapped = expr
            .strip_prefix("csv_text_cell(")
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or(&expr);
        assert_eq!(
            csv_kind_is_text(kind),
            expr.starts_with("csv_text_cell("),
            "the formula guard must be applied to exactly the text kinds, \
                 and {kind:?} disagrees: {expr}"
        );
        assert!(
            unwrapped.ends_with("unwrap_or_default()"),
            "nullable {kind:?} must serialize to an empty cell, got: {expr}"
        );
        let debug_fmt = concat!('{', ":?", '}');
        assert!(
            !expr.contains(debug_fmt),
            "nullable {kind:?} must not debug-format an Option, got: {expr}"
        );
    }
}

#[test]
fn csv_value_expr_handles_the_kinds_without_a_display_impl() {
    // `Blob` and `Vec<u8>` have no `Display`. An attachment is always
    // `Option<Blob>`, so nullability does not change its expression. Its key
    // ends in a browser-supplied filename that can begin with `=`, so it gets
    // the `csv_text_cell` guard; `Bytea` is `\x` + hex (#2330) and needs none.
    let attachment = csv_value_expr(&csv_test_field("cover", FieldKind::Attachment, false));
    assert_eq!(
        attachment,
        "csv_text_cell(self.cover.as_ref().map(|blob| blob.key.clone()).unwrap_or_default())"
    );
    assert_eq!(
        csv_value_expr(&csv_test_field("cover", FieldKind::Attachment, true)),
        attachment
    );
    assert_eq!(
        csv_value_expr(&csv_test_field("payload", FieldKind::Bytea, false)),
        "bytea_to_hex(&self.payload)"
    );
    assert_eq!(
        csv_value_expr(&csv_test_field("payload", FieldKind::Bytea, true)),
        "self.payload.as_deref().map(bytea_to_hex).unwrap_or_default()"
    );
    // An `Enum` column is the generated enum, not `String`, so `.clone()`
    // would yield the wrong type; it takes the `Display` arm.
    assert_eq!(
        csv_value_expr(&csv_test_field("status", FieldKind::Enum, false)),
        "self.status.to_string()"
    );
}

#[test]
fn csv_value_expr_json_uses_display_and_carries_the_formula_guard() {
    // #1341: `serde_json::Value` implements `Display`, so it uses `.to_string()`.
    // It still gets `csv_text_cell`, since a top-level negative number starts with `-`.
    assert_eq!(
        csv_value_expr(&csv_test_field("config", FieldKind::Json, false)),
        "csv_text_cell(self.config.to_string())"
    );
    assert_eq!(
        csv_value_expr(&csv_test_field("config", FieldKind::Json, true)),
        "csv_text_cell(self.config.as_ref().map(ToString::to_string).unwrap_or_default())"
    );
    assert!(csv_kind_is_text(FieldKind::Json));
}

#[test]
fn csv_schema_impl_headers_and_record_stay_the_same_length() {
    // `export_csv` writes `csv_columns()` as the header and `to_csv_record()`
    // per row; a length mismatch fails the first export with `UnequalLengths`.
    let fields = vec![
        csv_test_field("title", FieldKind::String, false),
        csv_test_field("views", FieldKind::I64, true),
        csv_test_field("cover", FieldKind::Attachment, true),
    ];
    let rendered = render_csv_schema_impl("Post", &fields);
    let headers = rendered
        .split_once("&[")
        .expect("csv_columns literal")
        .1
        .split_once(']')
        .expect("csv_columns literal end")
        .0;
    let record = rendered
        .split_once("vec![")
        .expect("to_csv_record literal")
        .1
        .split_once("\n        ]")
        .expect("to_csv_record literal end")
        .0;
    assert_eq!(
        headers.matches('"').count() / 2,
        record
            .lines()
            .filter(|l| l.trim_end().ends_with(','))
            .count(),
        "csv_columns and to_csv_record must have one entry each:\n{rendered}"
    );
    assert!(
        headers.starts_with("\"id\"") && headers.ends_with("\"created_at\""),
        "{headers}"
    );
}

#[test]
fn index_wires_allowlisted_sort_filter() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "body:Text".into(),
            "published:bool".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("list_query: ListQuery,"), "{routes}");
    assert!(
        routes.contains("repo.list(&list_query, &page_req)"),
        "{routes}"
    );
    assert!(routes.contains(".sortable(\"id\")"), "{routes}");
    assert!(routes.contains(".sortable(\"title\")"), "{routes}");
    assert!(
        routes.contains(".active_dir(list_query.direction())"),
        "{routes}"
    );
}

#[test]
fn index_data_table_cell_handles_nullable_field() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:Option<String>".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("unwrap_or_default"), "{routes}");
}

#[test]
fn index_data_table_has_show_link_column() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("paths::show(row.id)"), "{routes}");
    assert!(routes.contains("row.id"), "{routes}");
}

#[test]
fn sharded_index_uses_data_table() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["tenant_id:i64".into(), "title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                sharded: true,
                shard_key: Some("tenant_id".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("data_table("), "{routes}");
    assert!(routes.contains("from_shard"), "{routes}");
}

#[test]
fn live_index_keeps_sse_list_container() {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\n",
    )
    .unwrap();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            live: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("ul id=\"posts-list\""), "{routes}");
    assert!(routes.contains("sse-connect=(paths::events())"), "{routes}");
}

#[test]
fn plan_scaffold_live_views() {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\n",
    )
    .unwrap();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            live: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("/posts/events"));
    assert!(routes.contains("autumn_web::sse::stream"));
    assert!(routes.contains("hx-ext=\"sse\""));
    assert!(routes.contains("sse-connect=(paths::events())"));
    assert!(routes.contains("hx-swap=\"none\""));
    assert!(routes.contains("autumn_web::htmx::HTMX_JS_PATH"));
    assert!(routes.contains("autumn_web::htmx::HTMX_SSE_JS_PATH"));
    assert!(routes.contains("title: autumn_web::hooks::Patch::Set(new.title.clone())"));

    let main_rs = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(main_rs.contains("routes::posts::events"));

    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(repo.contains("broadcasts = true"));

    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(cargo.contains("\"ws\""));
    assert!(cargo.contains("\"maud\""));
    assert!(cargo.contains("\"htmx\""));
}

// ── property_list scaffold conformance (issue #1120) ──────────────────

#[test]
fn show_uses_property_list_widget_with_declared_fields() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "body:Text".into(),
            "published:bool".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("autumn_web::widgets::property_list"),
        "show must use property_list widget: {routes}"
    );
    assert!(
        routes.contains("\"Title\""),
        "show must list 'title' field: {routes}"
    );
    assert!(
        routes.contains("\"Body\""),
        "show must list 'body' field: {routes}"
    );
    assert!(
        routes.contains("\"Published\""),
        "show must list 'published' field: {routes}"
    );
    assert!(routes.contains("\"Id\""), "show must include id: {routes}");
    assert!(
        routes.contains("\"Created at\""),
        "show must include created_at: {routes}"
    );
}

#[test]
fn show_property_list_label_humanization() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "published_at:NaiveDateTime".into(),
            "user_name:String".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("\"Published at\""),
        "humanize must produce 'Published at': {routes}"
    );
    assert!(
        routes.contains("\"User name\""),
        "humanize must produce 'User name': {routes}"
    );
}

#[test]
fn show_includes_defaulted_fields_in_property_list() {
    // `#[default]` fields are left off the form but still shown.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "views:i64".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                defaults: vec!["views=0".to_string()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("\"Views\""),
        "show must include defaulted field 'views': {routes}"
    );
}

// ── state-machine transitions scaffold conformance (issue #1326) ──────

#[test]
fn scaffold_without_state_machine_emits_no_transition_wiring() {
    // Without a `:states(…)` field, `show` and the routes stay as they were
    // before #1326.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        !routes.contains("/transitions/"),
        "no-state-machine scaffold must not emit any transition route: {routes}"
    );
    assert!(
        !routes.contains("fn show_view"),
        "no-state-machine scaffold must not extract a show_view helper: {routes}"
    );
    assert!(
        !routes.contains("transition_controls"),
        "no-state-machine scaffold must not render transition controls: {routes}"
    );
    assert!(
        routes.contains(
            "pub async fn show(id: Path<i64>, mut db: Db, flash: Flash) -> AutumnResult<Markup> {"
        ),
        "no-state-machine `show` signature must be unchanged: {routes}"
    );
}

#[test]
fn scaffold_with_state_machine_emits_transition_route_and_controls() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Order",
        &["status:String:states(draft -> published: can_publish, published -> archived)".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/orders.rs")).unwrap();
    assert!(
        routes.contains("#[post(\"/orders/{id}/transitions/status\")]"),
        "must emit the transition POST route: {routes}"
    );
    assert!(
        routes.contains("pub async fn transition_status("),
        "must emit the transition handler: {routes}"
    );
    assert!(
        routes.contains("row.transition_status_to(&target)"),
        "transition handler must call transition_status_to: {routes}"
    );
    assert!(
        routes.contains("Ok(autumn_web::Redirect::to(&paths::show(*id)).into_response())"),
        "transition handler must 303-redirect on a legal edge: {routes}"
    );
    assert!(
        routes.contains("autumn_web::reexports::http::StatusCode::UNPROCESSABLE_ENTITY"),
        "transition handler must 422 on an illegal edge: {routes}"
    );
    assert!(
        routes.contains("async fn show_view("),
        "must extract a shared show_view helper: {routes}"
    );
    assert!(
            routes.contains("autumn_web::widgets::transition_controls(&paths::transition_status(row.id), \"status\", &row.status, Order::__AUTUMN_SM_STATUS_TRANSITIONS,"),
            "show view must render transition_controls for the state-machine field: {routes}"
        );
    assert!(
        routes.contains("transition_status,"),
        "paths! must register the transition route name: {routes}"
    );
    // #1326: a transition is authorized as `"update"` against the loaded row
    // before writing, so it cannot bypass the record policy (IDOR).
    assert!(
        routes.contains(
            "autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,"
        ),
        "transition handler must thread the State extractor when policy wiring is on: {routes}"
    );
    assert!(
        routes.contains("session: autumn_web::session::Session,"),
        "transition handler must thread the Session extractor when policy wiring is on: {routes}"
    );
    assert!(
            routes.contains(
                "autumn_web::authorization::authorize::<Order>(&state, &session, \"update\", &row).await?;"
            ),
            "transition handler must record-authorize the actor against the loaded row: {routes}"
        );
}

#[test]
fn scaffold_with_state_machine_no_policy_emits_no_authz_preamble() {
    // `--no-policy` still emits the transition route, without the authorize
    // preamble.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Order",
        &["status:String:states(draft -> published: can_publish, published -> archived)".into()],
        "20260427000000",
        &ScaffoldOptions {
            no_policy: true,
            ..Default::default()
        },
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/orders.rs");
    assert!(
        routes.contains("pub async fn transition_status("),
        "--no-policy state-machine scaffold must still emit the transition handler: {routes}"
    );
    assert!(
        !routes.contains("authorize::<Order>"),
        "--no-policy transition handler must not wire authorize: {routes}"
    );
    assert!(
        !routes.contains("session: autumn_web::session::Session"),
        "--no-policy transition handler must not thread a Session extractor: {routes}"
    );
}

#[test]
fn scaffold_with_state_machine_mounts_transition_route_in_main() {
    // #1326: the router must mount `transition_{field}`, or the show page's
    // `transition_controls` form 404s. Declaring it in `paths!` is not enough.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Order",
        &[
            "status:String:states(draft -> published, published -> archived)".into(),
            "title:String".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        main.contains("routes::orders::transition_status"),
        "main.rs must MOUNT the transition handler, not just declare it in paths!: {main}"
    );
    assert!(
        main.contains("routes::orders::update") && main.contains("routes::orders::destroy"),
        "standard CRUD handlers must still be mounted: {main}"
    );
}

#[test]
fn scaffold_without_state_machine_mounts_no_transition_route_in_main() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        !main.contains("transition_"),
        "no-state-machine scaffold must mount no transition route: {main}"
    );
    assert!(
        !main.contains("/transitions/"),
        "no-state-machine scaffold must reference no transition path: {main}"
    );
}

#[test]
fn scaffold_state_machine_field_is_transition_only_on_update() {
    // #1326: a `:states(…)` column changes only through its transition, so
    // update cannot set it and bypass the guards. Create still sets the
    // initial state, and show keeps the transition controls.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Order",
        &[
            "status:String:states(draft -> published, published -> archived)".into(),
            "title:String".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/orders.rs")).unwrap();

    // ── excluded from the update path ───────────────────────────
    assert!(
        !routes.contains("orders::status.eq(new.status.clone())"),
        "the update `.set((…))` tuple must exclude the state-machine column: {routes}"
    );
    assert!(
        routes.contains("orders::title.eq(new.title.clone())"),
        "the update `.set((…))` tuple must still set non-state columns: {routes}"
    );
    assert!(
        routes.contains("exclude_state_fields: bool"),
        "the shared form helper must take an exclude_state_fields flag: {routes}"
    );
    assert!(
        routes.contains("form = form.exclude(\"status\");"),
        "the form helper must exclude the state column when asked: {routes}"
    );
    assert!(
            routes.contains(
                "order_form_for(&changeset, paths::update(*id), \"Save\", csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref(), true)"
            ),
            "the EDIT form call must exclude the state field (pass `true`): {routes}"
        );

    // ── kept on the create path ──────────────────────
    assert!(
            routes.contains(
                "order_form_for(&changeset, paths::create(), \"Create\", csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref(), false)"
            ),
            "the CREATE form call must keep the state field (pass `false`): {routes}"
        );
    // Serde-defaulted so an update submit without the column still decodes.
    assert!(
        routes.contains("#[serde(default)]\n    pub status: String,"),
        "OrderForm must keep a serde-defaulted state column: {routes}"
    );
    assert!(
        routes.contains("status: form.status.clone(),"),
        "into_new must seed the initial state on create: {routes}"
    );

    // ── kept on the show page ──────────────────────
    assert!(
        routes.contains("transition_controls(&paths::transition_status(row.id), \"status\""),
        "the show view must still render the state column's transition controls: {routes}"
    );
}

#[test]
fn scaffold_without_state_machine_keeps_field_on_update_surfaces() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        !routes.contains("exclude_state_fields"),
        "no-state-machine form helper must not gain an exclude flag: {routes}"
    );
    assert!(
        routes.contains("posts::title.eq(new.title.clone())")
            && routes.contains("posts::body.eq(new.body.clone())"),
        "no-state-machine update must set every column: {routes}"
    );
}

#[test]
fn smoke_test_default_value_containing_semicolon_does_not_corrupt_sql() {
    // #1023: a String `--default` is emitted verbatim as `DEFAULT '...'`, so a
    // `;` inside it must not split the SQL into two `execute_sql` calls.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                defaults: vec!["title=hello;world".to_string()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        test.contains("DEFAULT 'hello;world'"),
        "generated default literal must survive intact: {test}"
    );
    assert_eq!(
        test.matches("CREATE TABLE").count(),
        1,
        "CREATE TABLE must appear in a single execute_sql call, not split across two: {test}"
    );
}

// ── enum field: generated out-of-set rejection smoke test (issue #1030) ─

#[test]
fn scaffold_smoke_test_asserts_out_of_set_post_rejected() {
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_status_enum(&tmp);

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        test.contains("CHECK (status IN ('draft', 'published', 'archived'))"),
        "the raw-INSERT test needs the real CHECK constraint in its setup SQL: {test}"
    );
    assert!(
        test.contains("fn posts_rejects_out_of_set_status"),
        "got:\n{test}"
    );
    assert!(test.contains(".assert_status(400)"), "got:\n{test}");
    assert!(
        test.contains(".assert_body_contains(\"status\")"),
        "got:\n{test}"
    );
    assert!(
        test.contains("is_err()"),
        "must assert the raw out-of-set INSERT fails at the DB layer: {test}"
    );
    assert!(
        test.contains("posts::table.count()"),
        "must assert zero rows were written: {test}"
    );
}

#[test]
fn scaffold_enum_rejection_test_creates_the_table_as_the_migration_does() {
    // Each test has its own empty database, so each test makes the table
    // with the same `CREATE TABLE` as the migration.
    let tmp = project_with_main(default_main());
    plan_and_execute_post_scaffold_with_status_enum(&tmp);
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();

    let enum_test_pos = test
        .find("fn posts_rejects_out_of_set_status")
        .unwrap_or_else(|| panic!("expected the enum rejection test: {test}"));
    for (name, setup) in [
        ("base", &test[..enum_test_pos]),
        ("enum-rejection", &test[enum_test_pos..]),
    ] {
        assert!(
            setup.contains("CREATE TABLE posts (") && !setup.contains("IF NOT EXISTS posts"),
            "the {name} test makes the table as the migration does: {setup}"
        );
    }
}

#[test]
fn scaffold_enum_rejection_test_creates_indexes_as_the_migration_does() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "status:enum{draft,published,archived}".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                indexes: vec!["title".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();

    let enum_test_pos = test
        .find("fn posts_rejects_out_of_set_status")
        .unwrap_or_else(|| panic!("expected the enum rejection test: {test}"));
    for (name, setup) in [
        ("base", &test[..enum_test_pos]),
        ("enum-rejection", &test[enum_test_pos..]),
    ] {
        assert!(
            setup.contains("CREATE INDEX idx_posts_title")
                && !setup.contains("IF NOT EXISTS idx_posts_title"),
            "the {name} test makes the index as the migration does: {setup}"
        );
    }
}

#[test]
fn scaffold_api_smoke_test_asserts_check_constraint_but_no_http_assertion() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "status:enum{draft,published,archived}".into(),
        ],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        test.contains("fn posts_rejects_out_of_set_status"),
        "got:\n{test}"
    );
    assert!(
        test.contains("is_err()"),
        "must assert the raw out-of-set INSERT fails at the DB layer: {test}"
    );
    assert!(
        !test.contains(".assert_status(400)"),
        "the --api smoke test has no HTML form route to POST to: {test}"
    );
}

#[test]
fn scaffold_smoke_test_absent_when_no_enum_fields() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        !test.contains("rejects_out_of_set"),
        "no enum field means no rejection test: {test}"
    );
}

#[test]
fn scaffold_validation_smoke_test_max_only_rule_exceeds_bound() {
    // A fixed-size invalid literal could satisfy a loose `max`, so the
    // samples scale with the declared bound.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec!["title=length:max=5".into()],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    let invalid_line = test
        .lines()
        .find(|l| l.contains("let invalid_body"))
        .expect("invalid_body line present");
    let invalid_title = invalid_line
        .split("title=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .expect("title value in invalid_body");
    assert!(
        invalid_title.len() > 5,
        "invalid value must exceed the declared max=5 bound: {invalid_line}"
    );

    let valid_line = test
        .lines()
        .find(|l| l.contains("let valid_body"))
        .expect("valid_body line present");
    let valid_title = valid_line
        .split("title=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .expect("title value in valid_body");
    assert!(
        valid_title.len() <= 5,
        "valid value must satisfy the declared max=5 bound: {valid_line}"
    );
}

#[test]
fn scaffold_validation_smoke_test_skips_absurdly_large_bound() {
    // A huge bound has no cheap correct sample: a capped one would assert
    // something false, an exact one is a multi-GB string. Skip the test.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec!["title=length:min=1000000000".into()],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        !test.contains("rejects_invalid_title_and_preserves_input"),
        "an absurdly large bound must not generate a smoke test: {test}"
    );
}

#[test]
fn scaffold_validation_smoke_test_skips_noop_min_zero_rule() {
    // `length:min=0` with no `max` accepts every string, including blank, so a smoke test that
    // expects 422 would fail against the real server (#1124).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec!["title=length:min=0".into()],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        !test.contains("rejects_invalid_title_and_preserves_input"),
        "a no-op length:min=0 rule must not generate a smoke test: {test}"
    );
}

#[test]
fn scaffold_validation_smoke_test_falls_back_past_noop_rule() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec![
                    "title=length:min=0".into(),
                    "body=length:min=1,max=200".into(),
                ],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        test.contains("rejects_invalid_body_and_preserves_input"),
        "the violatable body rule must be used instead of the no-op title rule: {test}"
    );
    assert!(
        !test.contains("rejects_invalid_title_and_preserves_input"),
        "the no-op title rule must not be used for the smoke test: {test}"
    );
}

#[test]
fn scaffold_validation_rejects_min_greater_than_max() {
    // No string satisfies `length:min=5,max=3`, so the field would be permanently invalid
    // (#1124).
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                validations: vec!["title=length:min=5,max=3".into()],
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, GenerateError::InvalidField { .. }),
        "expected min > max to be rejected, got {err:?}"
    );
}

#[test]
fn scaffold_multiple_enum_fields_each_use_own_variant_as_other_columns_sample() {
    // The other enum column's sample must be one of its own variants, or it trips its own CHECK
    // and the INSERT no longer isolates the column under test.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "status:enum{draft,published,archived}".into(),
            "priority:enum{low,high}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        test.contains(
            "INSERT INTO posts (status, priority) VALUES ('__not_a_real_variant__', 'low')"
        ),
        "got:\n{test}"
    );
    assert!(
        test.contains(
            "INSERT INTO posts (status, priority) VALUES ('draft', '__not_a_real_variant__')"
        ),
        "got:\n{test}"
    );
}

#[test]
fn scaffold_enum_rejection_test_isolates_check_failure_from_required_references_field() {
    // The required `references` column must not fail the out-of-set INSERT with an FK violation
    // before the CHECK under test fires.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "author:references".into(),
            "status:enum{draft,published,archived}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/post.rs")).unwrap();
    assert!(
        test.contains("INSERT INTO authors DEFAULT VALUES;"),
        "the stub `authors` table must be seeded so author_id=1 is a valid FK: {test}"
    );
    assert!(
        test.contains("INSERT INTO posts (author_id, status) VALUES (1, '__not_a_real_variant__')"),
        "got:\n{test}"
    );
}

// ── references field: scaffold + smoke-test wiring (issue #1026) ───────

#[test]
fn scaffold_references_field_emits_fk_column_constraint_and_index() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_comments/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("post_id BIGINT NOT NULL REFERENCES posts(id)"),
        "up.sql: {up}"
    );
    assert!(
        up.contains("CREATE INDEX idx_comments_post_id ON comments (post_id);"),
        "up.sql: {up}"
    );
}

#[test]
fn scaffold_references_field_warns_when_target_model_missing() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    // `check_reference_targets`'s "assuming table exists" warning, plus the scaffold's note
    // that the form falls back to a numeric id input.
    assert_eq!(plan.warnings.len(), 2, "warnings: {:?}", plan.warnings);
    assert!(plan.warnings[0].contains("posts"));
    assert!(
        plan.warnings[1].contains("numeric id input"),
        "warnings: {:?}",
        plan.warnings
    );
    assert!(
        plan.warnings[1].contains("Generate the 'post' model first"),
        "warnings: {:?}",
        plan.warnings
    );
}

// ── slug (issue #1260) ──────────────────────────────────────────────────

#[test]
fn scaffold_slug_field_migration_is_not_null_and_unique() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(up.contains("slug TEXT NOT NULL"), "up.sql: {up}");
    assert!(
        up.contains("CREATE UNIQUE INDEX idx_posts_slug_unique ON posts (slug);"),
        "up.sql: {up}"
    );
}

#[test]
fn scaffold_slug_field_adds_find_by_slug_to_repository_for_free() {
    // A slug is implicitly `unique`, so it gets the `find_by_<field>` every unique field gets
    // (#1032).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let repo = fs::read_to_string(tmp.path().join("src/repositories/post.rs")).unwrap();
    assert!(
        repo.contains("fn find_by_slug(slug: String) -> Vec<Post>;"),
        "repo: {repo}"
    );
}

#[test]
fn scaffold_slug_field_routes_key_off_slug_not_id() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains(r#"#[get("/posts/{slug}")]"#), "{routes}");
    assert!(
        routes.contains(r#"#[get("/posts/{slug}/edit", name = "edit")]"#),
        "{routes}"
    );
    assert!(
        routes.contains(r#"#[post("/posts/{slug}/update")]"#),
        "{routes}"
    );
    assert!(
        routes.contains(r#"#[post("/posts/{slug}/delete", name = "delete")]"#),
        "{routes}"
    );
    assert!(
        routes.contains("Path(__route_key): Path<String>"),
        "{routes}"
    );
    assert!(
        routes.contains("posts::table\n        .filter(posts::slug.eq(&__route_key))"),
        "{routes}"
    );
    // No HTML route attribute is keyed on `/{id}`. Doc comments still mention the id-keyed JSON
    // API (`PUT /api/posts/{id}`), so check the attributes, not the whole file.
    assert!(!routes.contains(r#"#[get("/posts/{id}"#), "{routes}");
    assert!(!routes.contains(r#"#[post("/posts/{id}"#), "{routes}");
    assert!(!routes.contains("Path<i64>"), "{routes}");
}

#[test]
fn scaffold_slug_field_show_returns_404_on_miss() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains(
            "        .first(&mut *db)\n        .await\n        .map_err(AutumnError::not_found)?;"
        ),
        "show/edit must map a missing row to a 404 via AutumnError::not_found: {routes}"
    );
}

#[test]
fn scaffold_slug_field_create_auto_derives_when_blank_with_collision_suffix() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("let mut new = into_new(changeset.data())?;"),
        "{routes}"
    );
    assert!(routes.contains("if new.slug.is_empty() {"), "{routes}");
    assert!(
        routes.contains("let base = autumn_web::slugify(&new.title);"),
        "{routes}"
    );
    assert!(
        routes.contains("candidate = format!(\"{base}-{suffix}\");"),
        "{routes}"
    );
    assert!(routes.contains("new.slug = candidate;"), "{routes}");
}

#[test]
fn scaffold_slug_field_update_also_auto_derives_when_blank() {
    // The slug input is optional on edit too, so clearing it must re-derive; otherwise the NOT
    // NULL column stores "" and the record's `/{slug}` route is unreachable.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert_eq!(
        routes.matches("if new.slug.is_empty() {").count(),
        2,
        "expected a derive block in both create and update: {routes}"
    );
    // The update probe excludes the record's own row, or re-deriving an unchanged title would
    // collide with itself.
    assert!(
        routes.contains(
            "posts::table\n                .filter(posts::slug.eq(&candidate))\n                \
                 .filter(posts::slug.ne(&__route_key))"
        ),
        "{routes}"
    );
}

#[test]
fn scaffold_slug_field_update_redirects_to_the_persisted_slug_not_the_stale_path_value() {
    // Redirect to the slug just saved: the old path value 404s once the slug changes.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains(
            "flash.success(\"Post updated\").await;\n    \
                 Ok(autumn_web::Redirect::to(&paths::show(&new.slug)).into_response())"
        ),
        "{routes}"
    );
}

#[test]
fn scaffold_slug_field_named_like_an_extractor_param_does_not_collide() {
    // A slug field named `db` (or `flash`, `body`, `csrf`, `session`) must not bind `Path(db)`,
    // which clashes with the handler's own `mut db: Db`. The extractor binds a fixed internal
    // name.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "db:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("Path(__route_key): Path<String>"),
        "{routes}"
    );
    assert!(!routes.contains("Path(db): Path<String>"), "{routes}");
    // The URL placeholder and schema column still use the real field name.
    assert!(routes.contains(r#"#[get("/posts/{db}")]"#), "{routes}");
    assert!(
        routes.contains("posts::table\n        .filter(posts::db.eq(&__route_key))"),
        "{routes}"
    );
    // Each handler declares exactly one `db` parameter. Scan the parameter list between
    // `fn <handler>(` and the `{` that opens the body.
    for handler in ["fn show(", "fn edit_form(", "fn update(", "fn destroy("] {
        let start = routes
            .find(handler)
            .unwrap_or_else(|| panic!("missing handler {handler} in generated routes: {routes}"));
        let body_start = routes[start..]
            .find(" -> AutumnResult")
            .unwrap_or_else(|| routes[start..].find('{').unwrap());
        let sig = &routes[start..start + body_start];
        assert_eq!(
            sig.matches("db: ").count(),
            1,
            "handler signature declares `db` more than once: {sig}"
        );
    }
}

#[test]
fn scaffold_slug_field_collision_loop_never_settles_on_the_reserved_new_segment() {
    // `GET /{plural}/new` is a static route that axum prefers over the `/{slug}` capture, so a
    // record whose slug is "new" would be unreachable. The derive loop must probe past it.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("if count == 0 && candidate != \"new\" {"),
        "{routes}"
    );
}

#[test]
fn scaffold_slug_field_collision_loop_also_reserves_search_when_searchable() {
    // `--searchable` adds the static `GET /{plural}/search`, which likewise shadows a slug of
    // "search".
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains("if count == 0 && candidate != \"new\" && candidate != \"search\" {"),
        "{routes}"
    );
}

#[test]
fn scaffold_slug_field_form_input_is_not_required() {
    // Auto-derive on blank only runs if a blank submission reaches the server; an HTML5
    // `required` on the slug input would block it in the browser. Only the column is
    // `NOT NULL`.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains(".exclude(\"slug\")"),
        "the slug field must be excluded from the derived (required-by-default) \
             control so it can be re-appended as optional: {routes}"
    );
    assert!(
        routes.contains("autumn_web::a11y::TextField::new(\"slug\")"),
        "{routes}"
    );
    // The slug control runs from its `TextField::new` call to the next `}})`.
    let start = routes
        .find("autumn_web::a11y::TextField::new(\"slug\")")
        .expect("slug TextField control");
    let end = routes[start..]
        .find("}})")
        .map_or(routes.len(), |i| start + i);
    let slug_control = &routes[start..end];
    assert!(
        !slug_control.contains(".required()"),
        "slug control must not be required: {slug_control}"
    );
}

#[test]
fn scaffold_slug_field_index_and_show_links_use_slug_not_id() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("paths::show(&row.slug)"), "{routes}");
    assert!(routes.contains("paths::edit(&row.slug)"), "{routes}");
    assert!(!routes.contains("paths::show(row.id)"), "{routes}");
    assert!(!routes.contains("paths::edit(row.id)"), "{routes}");
}

#[test]
fn scaffold_slug_requires_from_modifier() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("from"), "{err}");
}

#[test]
fn scaffold_slug_from_unknown_field_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["slug:slug{from:headline}".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("headline"), "{err}");
}

#[test]
fn scaffold_slug_with_live_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
        &ScaffoldOptions {
            live: true,
            ..ScaffoldOptions::default()
        },
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("--live"),
        "expected a `--live` rejection, got: {err}"
    );
}

#[test]
fn scaffold_slug_with_sharded_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                sharded: true,
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("--sharded"),
        "expected a `--sharded` rejection, got: {err}"
    );
}

#[test]
fn scaffold_slug_with_attachment_field_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "slug:slug{from:title}".into(),
            "cover:Attachment".into(),
        ],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("Attachment"), "{err}");
}

#[test]
fn scaffold_slug_with_state_machine_field_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "slug:slug{from:title}".into(),
            "status:String:states(draft -> published)".into(),
        ],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("states"), "{err}");
}

#[test]
fn scaffold_slug_from_defaulted_field_is_rejected() {
    // A `--default` column is dropped from `New{Pascal}`, so the create handler's `new.{from}`
    // read would not compile.
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                defaults: vec!["title=Untitled".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("title") && msg.contains("default"),
        "unexpected error: {msg}"
    );
}

#[test]
fn scaffold_smoke_test_creates_a_stub_referenced_table_before_the_real_one() {
    // Each generated test binary gets its own `TestDb`, so it cannot rely on another resource's
    // test having created the referenced table. `REFERENCES posts(id)` needs a stub `posts`
    // first.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/comment.rs")).unwrap();
    let stub_pos = test
        .find("CREATE TABLE IF NOT EXISTS posts")
        .unwrap_or_else(|| panic!("expected a stub `posts` table in the smoke test: {test}"));
    let real_pos = test
        .find("CREATE TABLE comments")
        .unwrap_or_else(|| panic!("expected the real `comments` table in the smoke test: {test}"));
    assert!(
        stub_pos < real_pos,
        "the stub referenced table must be created before the table under test: {test}"
    );
}

#[test]
fn scaffold_smoke_test_emits_one_stub_per_distinct_reference_target() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Follow",
        &["follower:references".into(), "followee:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/follow.rs")).unwrap();
    assert!(test.contains("CREATE TABLE IF NOT EXISTS followers"));
    assert!(test.contains("CREATE TABLE IF NOT EXISTS followees"));
}

#[test]
fn render_reference_stub_tables_sql_dedupes_identical_targets() {
    // Two references to the same table emit one `CREATE TABLE IF NOT EXISTS`. Built by hand
    // because `parse_fields` rejects duplicate column names.
    let fields = vec![
        Field {
            name: "author_id".to_string(),
            kind: FieldKind::References,
            nullable: false,
            variants: Vec::new(),
            unique: false,
            constraints: FieldConstraints::default(),
            state_machine: None,
        },
        Field {
            name: "author_id".to_string(),
            kind: FieldKind::References,
            nullable: true,
            variants: Vec::new(),
            unique: false,
            constraints: FieldConstraints::default(),
            state_machine: None,
        },
    ];
    assert_eq!(
        fields[0].reference_table(),
        fields[1].reference_table(),
        "test setup: both fields must target the same table"
    );
    let sql =
        render_reference_stub_tables_sql(DatabaseBackend::Postgres, &fields, "unrelated_table");
    assert_eq!(
        sql.matches("CREATE TABLE IF NOT EXISTS").count(),
        1,
        "identical targets must be de-duplicated: {sql}"
    );
}

#[test]
fn render_reference_stub_tables_sql_seeds_a_row_so_fk_id_1_is_valid() {
    // A raw INSERT against the table under test uses "1" for a NOT NULL `references` column, so
    // the stub must hold that row or the INSERT fails on the FK. Row 2 is the non-target value
    // `unique_sample_literal_variant` uses in the duplicate insert.
    let fields = super::super::dsl::parse_fields(&["author:references".into()]).unwrap();
    let sql = render_reference_stub_tables_sql(DatabaseBackend::Postgres, &fields, "posts");
    assert_eq!(
        sql,
        "CREATE TABLE IF NOT EXISTS authors (id BIGSERIAL PRIMARY KEY);\n\
             INSERT INTO authors DEFAULT VALUES;\n\
             INSERT INTO authors DEFAULT VALUES;\n",
        "got:\n{sql}"
    );
}

#[test]
fn render_reference_stub_tables_sql_seeds_only_once_per_distinct_target() {
    let fields = vec![
        Field {
            name: "author_id".to_string(),
            kind: FieldKind::References,
            nullable: false,
            variants: Vec::new(),
            unique: false,
            constraints: FieldConstraints::default(),
            state_machine: None,
        },
        Field {
            name: "author_id".to_string(),
            kind: FieldKind::References,
            nullable: true,
            variants: Vec::new(),
            unique: false,
            constraints: FieldConstraints::default(),
            state_machine: None,
        },
    ];
    let sql =
        render_reference_stub_tables_sql(DatabaseBackend::Postgres, &fields, "unrelated_table");
    assert_eq!(
        sql.matches("CREATE TABLE IF NOT EXISTS authors").count(),
        1,
        "two fields pointing at the same target must still only stub \
             (and seed) that table once, not once per field; got:\n{sql}"
    );
    assert_eq!(
        sql.matches("INSERT INTO authors DEFAULT VALUES;").count(),
        2,
        "got:\n{sql}"
    );
}

#[test]
fn render_reference_stub_tables_sql_skips_own_table() {
    // A self-reference targets the model's own table, which the real `CREATE TABLE` creates
    // right after; a stub would collide with it.
    let fields = super::super::dsl::parse_fields(&["category:references".into()]).unwrap();
    assert_eq!(fields[0].reference_table().as_deref(), Some("categories"));
    let sql = render_reference_stub_tables_sql(DatabaseBackend::Postgres, &fields, "categories");
    assert!(sql.is_empty(), "must not stub the model's own table: {sql}");
}

#[test]
fn scaffold_self_referential_reference_compiles_one_create_table() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Category",
        &["name:String".into(), "category:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let test = fs::read_to_string(tmp.path().join("tests/category.rs")).unwrap();
    assert_eq!(
        test.matches("CREATE TABLE").count(),
        1,
        "a self-referential FK must not stub its own table before creating it for real: {test}"
    );
    assert!(test.contains("category_id BIGINT NOT NULL REFERENCES categories(id)"));
}

// ── decimal sample literals fit tightly-scaled columns (issue #1038) ────

#[test]
fn decimal_literal_at_scale_never_reaches_one() {
    // Every sample literal must stay strictly under `1` for scale >= 1,
    // so it fits even the tightest valid column (`decimal{scale,scale}`,
    // whose range is `(-1,1)`) regardless of how large `precision` is.
    for scale in 1..=6 {
        for digit in [1, 2, 3] {
            let literal = decimal_literal_at_scale(scale, digit);
            let value: f64 = literal.parse().unwrap();
            assert!(
                value.abs() < 1.0,
                "decimal_literal_at_scale({scale}, {digit}) = {literal} must be < 1"
            );
        }
    }
}

#[test]
fn decimal_sample_literals_are_pairwise_distinct_at_every_scale() {
    for scale in 0..=6 {
        let a = sql_sample_literal(
            DatabaseBackend::Postgres,
            FieldKind::Decimal {
                precision: scale.max(1) + 1,
                scale,
            },
        );
        let b = unique_sample_literal(
            DatabaseBackend::Postgres,
            FieldKind::Decimal {
                precision: scale.max(1) + 1,
                scale,
            },
        );
        let c = unique_sample_literal_variant(
            DatabaseBackend::Postgres,
            FieldKind::Decimal {
                precision: scale.max(1) + 1,
                scale,
            },
        );
        assert!(a != b && b != c && a != c, "scale {scale}: {a}, {b}, {c}");
    }
}

#[test]
fn json_sample_literals_are_pairwise_distinct_and_valid_jsonb() {
    let a = sql_sample_literal(DatabaseBackend::Postgres, FieldKind::Json);
    let b = unique_sample_literal(DatabaseBackend::Postgres, FieldKind::Json);
    let c = unique_sample_literal_variant(DatabaseBackend::Postgres, FieldKind::Json);
    assert!(a != b && b != c && a != c, "{a}, {b}, {c}");
    for literal in [&a, &b, &c] {
        assert!(
            literal.ends_with("'::jsonb"),
            "must be a jsonb-cast SQL literal: {literal}"
        );
        let inner = literal
            .trim_start_matches('\'')
            .trim_end_matches("'::jsonb");
        assert!(
            serde_json::from_str::<serde_json::Value>(inner).is_ok(),
            "{literal} must contain valid JSON"
        );
    }
}

#[test]
fn json_seed_value_varies_per_row_for_unique_columns() {
    // A constant `'{}'::jsonb` would collide on the second row of the `--api` smoke test's seed
    // for a `unique` json column, so the value must vary with `g` (#1341).
    let f = csv_test_field("config", FieldKind::Json, false);
    let expr = sql_seed_value_expr(DatabaseBackend::Postgres, &f);
    assert!(
        expr.contains(" g "),
        "must vary per row via the generate_series index: {expr}"
    );
    assert!(
        expr.ends_with("::jsonb"),
        "must be a jsonb-cast expression: {expr}"
    );
    assert!(
        serde_json::from_str::<serde_json::Value>("{\"seed\": 1}").is_ok(),
        "sanity: the woven shape is valid JSON"
    );
}

#[test]
fn enum_rejection_insert_sql_fits_tightly_scaled_decimal_column() {
    // A fixed "1.0" sample overflows `NUMERIC(1,1)` (range `(-1,1)`) and would fail the enum
    // test for an unrelated reason.
    let status = Field {
        name: "status".to_string(),
        kind: FieldKind::Enum,
        nullable: false,
        variants: vec!["a".to_string(), "b".to_string()],
        unique: false,
        constraints: FieldConstraints::default(),
        state_machine: None,
    };
    let weight = Field {
        name: "weight".to_string(),
        kind: FieldKind::Decimal {
            precision: 1,
            scale: 1,
        },
        nullable: false,
        variants: Vec::new(),
        unique: false,
        constraints: FieldConstraints::default(),
        state_machine: None,
    };
    let fields = vec![status.clone(), weight];
    let sql = enum_rejection_insert_sql(
        DatabaseBackend::Postgres,
        "items",
        &fields,
        &status,
        &BTreeMap::new(),
    );
    assert!(
        sql.contains("weight) VALUES ('__not_a_real_variant__', 0.1)"),
        "expected a scale-fitting 0.1 literal for NUMERIC(1,1), got: {sql}"
    );
}

#[test]
fn scaffold_decimal_field_warns_when_existing_rust_decimal_dep_lacks_diesel_feature() {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nrust_decimal = \"1\"\n",
    )
    .unwrap();
    let plan = plan_scaffold(
        tmp.path(),
        "Product",
        &["price:decimal".into()],
        "20260427000000",
    )
    .unwrap();
    assert_eq!(plan.warnings.len(), 1, "warnings: {:?}", plan.warnings);
    assert!(plan.warnings[0].contains("rust_decimal"));
    assert!(plan.warnings[0].contains("db-diesel2-postgres"));
}

// ── Record-level authorization scaffolding (issue #1125) ───────────────

fn scaffold_paths(plan: &Plan) -> Vec<String> {
    plan.actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(&plan.project_root)
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect()
}

fn action_contents(plan: &Plan, suffix: &str) -> String {
    plan.actions
        .iter()
        .find(|a| {
            a.path()
                .to_string_lossy()
                .replace('\\', "/")
                .ends_with(suffix)
        })
        .map(|a| match a {
            Action::Create { contents, .. } | Action::Modify { contents, .. } => contents.clone(),
            _ => String::new(),
        })
        .unwrap_or_default()
}

#[test]
fn default_scaffold_emits_policy_file_and_registration() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "user_id:i64".into()],
        "20260427000000",
    )
    .unwrap();
    let paths = scaffold_paths(&plan);
    assert!(
        paths.iter().any(|p| p == "src/policies/post.rs"),
        "{paths:?}"
    );
    assert!(
        paths.iter().any(|p| p == "src/policies/mod.rs"),
        "{paths:?}"
    );

    let policy = action_contents(&plan, "src/policies/post.rs");
    assert!(
        policy.contains("impl Policy<Post> for PostPolicy"),
        "{policy}"
    );
    assert!(policy.contains("Some(post.user_id)"), "{policy}");

    let main = action_contents(&plan, "src/main.rs");
    assert!(
        main.contains(".policy::<crate::models::post::Post, _>"),
        "{main}"
    );
    assert!(
        main.contains(".scope::<crate::models::post::Post, _>"),
        "{main}"
    );
    assert!(main.contains("mod policies;"), "{main}");
}

#[test]
fn owner_scaffold_authorizes_mutating_handlers_and_scopes_index() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "user_id:i64".into()],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    // edit/update/destroy authorize inline, and bulk_delete authorizes each selected row
    // (#1312).
    assert_eq!(
        routes
            .matches("autumn_web::authorization::authorize::<Post>")
            .count(),
        4,
        "edit/update/destroy/bulk_delete must each authorize: {routes}"
    );
    assert!(routes.contains("\"edit\", &row"), "{routes}");
    assert!(routes.contains("\"update\", &current"), "{routes}");
    assert!(routes.contains("\"delete\", &current"), "{routes}");
    assert!(
        routes.contains("autumn_web::authorization::authorize_create::<Post>(&state, &session)"),
        "create must authorize_create: {routes}"
    );
    assert!(routes.contains("pub async fn create("), "{routes}");
    // `list_scoped` applies the owner scope plus the allowlisted sort/filter (#1841).
    assert!(
        routes.contains("repo.list_scoped(owner_id, &list_query, &page_req)"),
        "index must scope through list_scoped: {routes}"
    );
    assert!(
        !routes.contains("repo.list(&list_query") && !routes.contains("repo.page("),
        "owner-scoped index must not call the unscoped list/page: {routes}"
    );
    assert!(
        routes.contains("PolicyContext::from_request(&state, &session)"),
        "{routes}"
    );
    let smoke = action_contents(&plan, "tests/post.rs");
    assert!(
        smoke.contains("cross_user_mutations_are_forbidden"),
        "{smoke}"
    );
    assert!(smoke.contains("ForbiddenResponse::Forbidden403"), "{smoke}");
}

#[test]
fn live_owner_scaffold_authorizes_mutating_handlers_and_scopes_index() {
    // `--live` gains the same authorization and keeps its SSE `<ul>` island (#1830).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "author_id:i64".into()],
        "20260427000000",
        &ScaffoldOptions {
            live: true,
            ..Default::default()
        },
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    // edit / update / destroy each carry an inline authorize call.
    assert_eq!(
        routes
            .matches("autumn_web::authorization::authorize::<Post>")
            .count(),
        3,
        "live edit/update/destroy must each authorize: {routes}"
    );
    assert!(routes.contains("\"edit\", &row"), "{routes}");
    assert!(routes.contains("\"update\", &current"), "{routes}");
    assert!(routes.contains("\"delete\", &current"), "{routes}");
    assert!(
        routes.contains("let current: Post = repo.find_by_id(*id).await?"),
        "live variant must load current row via the repository: {routes}"
    );
    assert!(
        routes.contains("autumn_web::authorization::authorize_create::<Post>(&state, &session)"),
        "live create must authorize_create: {routes}"
    );
    assert!(
        routes.contains("posts::author_id.eq(owner_id)"),
        "live index must filter by owner: {routes}"
    );
    assert!(
        routes.contains("PolicyContext::from_request(&state, &session)"),
        "{routes}"
    );
    assert!(
        routes.contains("ul id=\"posts-list\"") && routes.contains("sse-connect=(paths::events())"),
        "live owner index must keep the SSE ul island: {routes}"
    );
}

#[test]
fn sharded_owner_scaffold_authorizes_mutating_handlers_and_scopes_index() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "author_id:i64".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                sharded: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert_eq!(
        routes
            .matches("autumn_web::authorization::authorize::<Post>")
            .count(),
        3,
        "sharded edit/update/destroy must each authorize: {routes}"
    );
    assert!(routes.contains("\"edit\", &row"), "{routes}");
    assert!(routes.contains("\"update\", &current"), "{routes}");
    assert!(routes.contains("\"delete\", &current"), "{routes}");
    assert!(
        routes.contains(
            "let current: Post = PgPostRepository::from_shard(&db).find_by_id(*id).await?"
        ),
        "sharded variant must load current row via from_shard: {routes}"
    );
    assert!(
        routes.contains("autumn_web::authorization::authorize_create::<Post>(&state, &session)"),
        "sharded create must authorize_create: {routes}"
    );
    assert!(
        routes.contains("posts::author_id.eq(owner_id)"),
        "sharded index must filter by owner: {routes}"
    );
    assert!(
        routes.contains("mut db: ShardedDb") && !routes.contains("mut db: Db"),
        "sharded handlers must use ShardedDb, not Db: {routes}"
    );
}

#[test]
fn attachment_owner_scaffold_authorizes_reusing_state_wrapper() {
    // Attachment handlers already take a `state` wrapper for the multipart upload;
    // authorization reuses it (`&*state`) and adds only `session` (#1830).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "author_id:i64".into(),
            "avatar:Attachment".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    // create/update deref the reused wrapper; edit/destroy take the full pair.
    assert!(
        routes.contains("autumn_web::authorization::authorize_create::<Post>(&*state, &session)"),
        "attachment create must authorize_create via &*state: {routes}"
    );
    assert!(
        routes.contains(
            "autumn_web::authorization::authorize::<Post>(&*state, &session, \"update\", &current)"
        ),
        "attachment update must authorize via &*state: {routes}"
    );
    assert!(
        routes.contains(
            "autumn_web::authorization::authorize::<Post>(&state, &session, \"delete\", &current)"
        ),
        "attachment destroy must authorize via &state: {routes}"
    );
    assert!(
        routes.contains(
            "autumn_web::authorization::authorize::<Post>(&state, &session, \"edit\", &row)"
        ),
        "attachment edit must authorize via &state: {routes}"
    );
    assert!(
            !routes.contains(
                "autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,\n    body: Bytes"
            ) && !routes.contains(
                "autumn_web::extract::State(state): autumn_web::extract::State<autumn_web::AppState>,\n    mut multipart"
            ),
            "attachment create/update must not inject a duplicate State extractor: {routes}"
        );
    // The attachment index also scopes through `list_scoped` (#1841).
    assert!(
        routes.contains("repo.list_scoped(owner_id, &list_query, &page_req)"),
        "attachment index must scope through list_scoped: {routes}"
    );
    assert!(
        routes.contains("PolicyContext::from_request(&state, &session)"),
        "attachment index must resolve owner_id from the policy context: {routes}"
    );
}

#[test]
fn no_policy_flag_reverts_to_secured_only() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "user_id:i64".into()],
        "20260427000000",
        &ScaffoldOptions {
            no_policy: true,
            ..Default::default()
        },
    )
    .unwrap();
    let paths = scaffold_paths(&plan);
    assert!(
        !paths.iter().any(|p| p.starts_with("src/policies/")),
        "--no-policy must not emit a policies file: {paths:?}"
    );
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        !routes.contains("authorize::<Post>"),
        "--no-policy must not wire authorize: {routes}"
    );
    assert!(
        !routes.contains("authorize_create::<Post>"),
        "--no-policy must not wire authorize_create: {routes}"
    );
    let main = action_contents(&plan, "src/main.rs");
    assert!(
        !main.contains(".policy::<"),
        "--no-policy must not register a policy: {main}"
    );
}

#[test]
fn no_owner_scaffold_authorizes_via_authenticated_policy_without_scoping_index() {
    // The no-owner policy allows any authenticated user, so a fresh scaffold never 403s. With
    // no owner column the index is not owner-scoped (#1830).
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
    )
    .unwrap();
    // Policy generated (authenticated check + SECURITY TODO) and registered.
    let policy = action_contents(&plan, "src/policies/post.rs");
    assert!(
        policy.contains("// SECURITY TODO: this only checks authentication"),
        "{policy}"
    );
    assert!(
        policy.contains("Box::pin(async move { ctx.is_authenticated() })"),
        "no-owner can_update/can_delete must authenticate-check: {policy}"
    );
    let main = action_contents(&plan, "src/main.rs");
    assert!(
        main.contains(".policy::<crate::models::post::Post, _>"),
        "{main}"
    );
    // edit/update/destroy authorize inline; create runs `authorize_create`.
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert_eq!(
        routes
            .matches("autumn_web::authorization::authorize::<Post>")
            .count(),
        4,
        "no-owner edit/update/destroy/bulk_delete must each authorize: {routes}"
    );
    assert!(
        routes.contains("autumn_web::authorization::authorize_create::<Post>(&state, &session)"),
        "no-owner create must authorize_create: {routes}"
    );
    assert!(
        !routes.contains(".eq(owner_id)"),
        "no-owner index must not be owner-scoped: {routes}"
    );
    assert!(
        !routes.contains("PolicyContext::from_request(&state, &session)"),
        "no-owner index must not build a PolicyContext for owner filtering: {routes}"
    );
}

#[test]
fn api_scaffold_never_generates_policy() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "user_id:i64".into()],
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
    let paths = scaffold_paths(&plan);
    assert!(
        !paths.iter().any(|p| p.starts_with("src/policies/")),
        "--api must not emit a policy: {paths:?}"
    );
}

#[test]
fn policy_registration_survives_scaffold_destroy_round_trip() {
    let tmp = project_with_main(default_main());
    let main_path = tmp.path().join("src/main.rs");
    let original_main = fs::read_to_string(&main_path).unwrap();

    plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "user_id:i64".into()],
        "20260427000000",
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    assert!(tmp.path().join("src/policies/post.rs").exists());
    assert!(
        fs::read_to_string(&main_path)
            .unwrap()
            .contains(".policy::<")
    );

    plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "user_id:i64".into()],
        "20260427000000",
    )
    .unwrap()
    .revert(Flags::default())
    .unwrap();
    assert!(!tmp.path().join("src/policies/post.rs").exists());
    assert!(!tmp.path().join("src/policies").exists());
    assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
}

// ── submit-token live-validation exempt_paths (issue #1360) ──────────────

#[test]
fn submit_token_exempt_appends_fresh_block_when_absent() {
    let existing = "[server]\nport = 3000\n";
    let out = append_submit_token_exempt_to_toml(existing, "posts", "validate")
        .expect("absent exemption must be inserted");
    assert!(out.contains("[security.submit_token]"), "{out}");
    assert!(
        out.contains("exempt_paths = [\"/posts/validate\"]"),
        "{out}"
    );
    assert!(out.contains("[server]"), "{out}");
}

#[test]
fn submit_token_exempt_is_idempotent() {
    let existing = "[security.submit_token]\nexempt_paths = [\"/posts/validate\"]\n";
    let out = append_submit_token_exempt_to_toml(existing, "posts", "validate");
    assert_eq!(
        out, None,
        "re-adding the same prefix must be a no-op returning None"
    );
}

#[test]
fn submit_token_exempt_merges_into_existing_array() {
    let existing = "[security.submit_token]\nttl_secs = 900\nexempt_paths = [\"/webhooks/x\"]\n";
    let out = append_submit_token_exempt_to_toml(existing, "posts", "validate")
        .expect("a new prefix must be merged into the existing array");
    assert!(out.contains("\"/webhooks/x\""), "{out}");
    assert!(out.contains("\"/posts/validate\""), "{out}");
    assert!(out.contains("ttl_secs = 900"), "{out}");
    assert_eq!(out.matches("exempt_paths").count(), 1, "{out}");
}

#[test]
fn submit_token_exempt_merges_into_commented_multiline_array() {
    // The new path goes in as a real array element before `]`, never after a `#` comment, which
    // would produce invalid TOML like `[..., # api, "/posts/validate"]`.
    let existing = "\
[security.submit_token]
exempt_paths = [
    \"/api\", # public api, never guarded
    \"/webhooks/x\",
]
";
    let out = append_submit_token_exempt_to_toml(existing, "posts", "validate")
        .expect("a new prefix must be merged into the commented array");
    let parsed: toml::Value =
        toml::from_str(&out).unwrap_or_else(|e| panic!("merged TOML must parse: {e}\n{out}"));
    let paths = parsed["security"]["submit_token"]["exempt_paths"]
        .as_array()
        .expect("exempt_paths must be an array");
    let values: Vec<&str> = paths.iter().filter_map(toml::Value::as_str).collect();
    assert!(values.contains(&"/api"), "{out}");
    assert!(values.contains(&"/webhooks/x"), "{out}");
    assert!(values.contains(&"/posts/validate"), "{out}");
    assert!(out.contains("# public api, never guarded"), "{out}");
    assert_eq!(out.matches("exempt_paths").count(), 1, "{out}");
}

#[test]
fn submit_token_exempt_inserts_key_when_block_lacks_it() {
    let existing = "[security.submit_token]\nttl_secs = 900\n";
    let out = append_submit_token_exempt_to_toml(existing, "posts", "validate")
        .expect("a block lacking the key must gain one");
    assert!(
        out.contains("exempt_paths = [\"/posts/validate\"]"),
        "{out}"
    );
    assert!(out.contains("ttl_secs = 900"), "{out}");
}

#[test]
fn submit_token_exempt_prefix_covers_only_validation_routes() {
    // The exemption is a route prefix, independent of `security.submit_token.field_name`. It
    // covers the per-field validation routes, never the create route.
    assert_eq!(
        submit_token_exempt_prefix("posts", "validate"),
        "/posts/validate"
    );
}

#[test]
fn remove_submit_token_exempt_drops_fresh_block() {
    let existing = "[server]\nport = 3000\n";
    let added = append_submit_token_exempt_to_toml(existing, "posts", "validate")
        .expect("fresh block must be added");
    let removed = remove_submit_token_exempt_from_toml(&added, "posts", "validate");
    assert!(!removed.contains("/posts/validate"), "{removed}");
    assert!(!removed.contains("[security.submit_token]"), "{removed}");
    assert!(removed.contains("[server]"), "{removed}");
}

#[test]
fn remove_submit_token_exempt_keeps_other_entries() {
    let existing =
        "[security.submit_token]\nexempt_paths = [\"/webhooks/x\", \"/posts/validate\"]\n";
    let removed = remove_submit_token_exempt_from_toml(existing, "posts", "validate");
    assert!(removed.contains("\"/webhooks/x\""), "{removed}");
    assert!(!removed.contains("/posts/validate"), "{removed}");
    assert!(removed.contains("[security.submit_token]"), "{removed}");
}

#[test]
fn remove_submit_token_exempt_ignores_hand_edited_value() {
    // Never touch an array that no longer carries our exact prefix.
    let existing = "[security.submit_token]\nexempt_paths = [\"/custom/only\"]\n";
    let removed = remove_submit_token_exempt_from_toml(existing, "posts", "validate");
    assert_eq!(removed, existing);
}

#[test]
fn live_validation_scaffold_exempts_validation_routes_in_autumn_toml() {
    // The exemption is route-based, so it holds under a custom submit-token field name; the
    // `hx-params` filter only strips the default `_submit_token`.
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("autumn.toml"),
        "[security.submit_token]\nfield_name = \"_confirm\"\n",
    )
    .unwrap();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260712000000",
        &ScaffoldOptions {
            live_validation: true,
            ..Default::default()
        },
    )
    .unwrap();

    let toml_action = plan
        .actions
        .iter()
        .rev()
        .find_map(|a| match a {
            Action::Modify { path, contents } if path.ends_with("autumn.toml") => {
                Some(contents.clone())
            }
            _ => None,
        })
        .expect("live-validation scaffold must modify autumn.toml");
    assert!(
        toml_action.contains("\"/posts/validate\""),
        "autumn.toml must exempt the validation route prefix:\n{toml_action}"
    );
    assert!(
        toml_action.contains("field_name = \"_confirm\""),
        "{toml_action}"
    );
}

#[test]
fn non_live_validation_scaffold_does_not_touch_autumn_toml_exempt() {
    let tmp = project_with_main(default_main());
    fs::write(tmp.path().join("autumn.toml"), "[server]\nport = 3000\n").unwrap();
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260712000000",
    )
    .unwrap();
    let touches_toml = plan
        .actions
        .iter()
        .any(|a| a.path().ends_with("autumn.toml"));
    assert!(
        !touches_toml,
        "a plain scaffold (no --live-validation) must not add submit-token exemptions"
    );
}

// ── richtext scaffolding (issue #1255) ─────────────────────────────────

/// Plan `autumn generate scaffold Post title:String body:richtext` against
/// a fresh project — the exact command the issue's success metric names.
fn richtext_scaffold_plan(tmp: &TempDir) -> Plan {
    plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:richtext".into()],
        "20260731000000",
    )
    .unwrap()
}

#[test]
fn richtext_scaffold_form_uses_the_markdown_editor_widget() {
    let tmp = project_with_main(default_main());
    let plan = richtext_scaffold_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        routes.contains("rich_text_area"),
        "the form must render the Markdown editor, not a bare textarea:\n{routes}"
    );
    // The non-richtext column keeps its ordinary control.
    assert!(routes.contains("\"title\""), "{routes}");
}

#[test]
fn richtext_scaffold_show_view_renders_through_the_sanitizer() {
    let tmp = project_with_main(default_main());
    let plan = richtext_scaffold_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        routes.contains("autumn_web::markdown::render_user_content(&row.body)"),
        "the show view must render the stored Markdown through the sanitizing \
             helper:\n{routes}"
    );
    // …and never through the trusted-content renderer or a raw passthrough.
    assert!(
        !routes.contains("markdown::render(&row.body)"),
        "the trusted-content renderer must never see user input:\n{routes}"
    );
    assert!(
        !routes.contains("PreEscaped(&row.body)"),
        "the raw source must never be emitted pre-escaped:\n{routes}"
    );
}

#[test]
fn richtext_scaffold_index_view_shows_escaped_source_not_markup() {
    let tmp = project_with_main(default_main());
    let plan = richtext_scaffold_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/posts.rs");
    // Index cells render the source as escaped text: a table cell must not carry block-level
    // markup. `columns: Vec<` also matches `let mut columns:` (bulk-select column, #1312).
    let columns = routes
        .split_once("columns: Vec<")
        .expect("index columns block")
        .1;
    let columns = columns.split_once("];").unwrap().0;
    assert!(
        !columns.contains("render_user_content"),
        "index cells render the source as escaped text, not HTML:\n{columns}"
    );
}

#[test]
fn richtext_scaffold_generates_a_preview_route() {
    let tmp = project_with_main(default_main());
    let plan = richtext_scaffold_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        routes.contains("#[post(\"/posts/preview/body\")]"),
        "a richtext column needs a preview endpoint for the htmx live \
             preview:\n{routes}"
    );
    assert!(routes.contains("pub async fn preview_body("), "{routes}");
    let handler = routes
        .split_once("pub async fn preview_body(")
        .unwrap()
        .1
        .split_once("\n}\n")
        .unwrap()
        .0;
    assert!(
        handler.contains("render_user_content"),
        "the preview must be sanitized exactly like the show view:\n{handler}"
    );
    // The typed path helper is exported so the form can link to it.
    assert!(routes.contains("preview_body"), "{routes}");
}

#[test]
fn non_nullable_richtext_gets_a_required_signal() {
    // A non-nullable richtext needs `required`/`aria-required` like every other control:
    // `String` and `TEXT NOT NULL` both accept `""`, so an empty editor would save a blank
    // body.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["body:richtext".into(), "note:Option<richtext>".into()],
        "20260731000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        routes.contains("required_rich_text_area_htmx_with_token_field(changeset, \"body\""),
        "a non-nullable richtext column needs the required variant:\n{routes}"
    );
    assert!(
        routes.contains("rich_text_area_htmx_with_token_field(changeset, \"note\""),
        "a nullable richtext column keeps the optional variant:\n{routes}"
    );
    assert!(
        !routes.contains("required_rich_text_area_htmx_with_token_field(changeset, \"note\""),
        "leaving a nullable column blank is valid — no required signal:\n{routes}"
    );
}

#[test]
fn richtext_preview_does_not_depend_on_the_rest_of_the_form_decoding() {
    // The preview `hx-include`s the whole form. Decoding the full form struct would fail on any
    // blank typed field (`count=` into an `i64`) and blank the preview until every field is
    // filled.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["body:richtext".into(), "count:i64".into()],
        "20260731000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    let handler = routes
        .split_once("pub async fn preview_body(")
        .expect("preview handler")
        .1
        .split_once("\n}\n")
        .unwrap()
        .0;
    assert!(
        handler.contains("field_from_urlencoded"),
        "the preview must read its one field leniently:\n{handler}"
    );
    assert!(
        !handler.contains("decode_form"),
        "whole-form decode couples the preview to every other field's \
             validity:\n{handler}"
    );
    assert!(
        handler.contains("render_user_content"),
        "the preview must still be sanitized:\n{handler}"
    );
}

#[test]
fn richtext_scaffold_enables_the_markdown_feature() {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\n",
    )
    .unwrap();
    let plan = richtext_scaffold_plan(&tmp);
    let cargo = action_contents(&plan, "Cargo.toml");
    assert!(
        cargo.contains("markdown"),
        "a richtext scaffold must enable autumn-web's `markdown` feature so \
             `render_user_content` resolves:\n{cargo}"
    );
}

#[test]
fn richtext_scaffold_exempts_the_preview_route_from_the_submit_token() {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("autumn.toml"),
        "[security.submit_token]\nfield_name = \"_confirm\"\n",
    )
    .unwrap();
    let plan = richtext_scaffold_plan(&tmp);
    let toml = action_contents(&plan, "autumn.toml");
    assert!(
        toml.contains("/posts/preview"),
        "the preview POST hx-includes the whole form, so it must not spend \
             the one-time submit token under a custom field name:\n{toml}"
    );
    assert!(
        plan.reverts.iter().any(|r| matches!(
            r,
            Revert::SubmitTokenValidateExempt { segment, .. } if segment == "preview"
        )),
        "the inserted preview exemption must be reverted on destroy"
    );
}

#[test]
fn defaulted_richtext_column_mounts_no_preview_route() {
    // A `--default`ed column has no form field and no `preview_{field}` handler, so mounting
    // one in `main.rs` would not compile.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:richtext".into()],
        "20260731000000",
        &ScaffoldOptions {
            model: ModelOptions {
                defaults: vec!["body=hi".to_owned()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    let main_rs = action_contents(&plan, "src/main.rs");
    assert_eq!(
        routes.contains("pub async fn preview_body("),
        main_rs.contains("routes::posts::preview_body"),
        "the mounted route set must match the handlers actually emitted\n\
             routes:\n{routes}\nmain:\n{main_rs}"
    );
    // The show view still displays the column, so the feature is still needed.
    assert!(
        routes.contains("render_user_content(&row.body)"),
        "a defaulted richtext column still renders on the detail page:\n{routes}"
    );
}

#[test]
fn api_richtext_scaffold_skips_the_html_only_wiring() {
    // `--api` has no form or show view, so the `markdown` feature and the preview exemption
    // would be dead weight.
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("autumn.toml"),
        "[security.submit_token]\nfield_name = \"_confirm\"\n",
    )
    .unwrap();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:richtext".into()],
        "20260731000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap();
    let cargo = action_contents(&plan, "Cargo.toml");
    assert!(
        !cargo.contains("\"markdown\""),
        "--api has no view that renders Markdown:\n{cargo}"
    );
    let toml = action_contents(&plan, "autumn.toml");
    assert!(
        !toml.contains("/posts/preview"),
        "--api generates no preview route to exempt:\n{toml}"
    );
}

#[test]
fn non_richtext_scaffold_stays_untouched_by_the_richtext_wiring() {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\n",
    )
    .unwrap();
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260731000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(!routes.contains("rich_text_area"), "{routes}");
    assert!(!routes.contains("render_user_content"), "{routes}");
    assert!(!routes.contains("/posts/preview"), "{routes}");
    let cargo = action_contents(&plan, "Cargo.toml");
    assert!(
        !cargo.contains("markdown"),
        "a scaffold with no richtext column must not pull in the markdown \
             feature:\n{cargo}"
    );
}

#[test]
fn live_validation_scaffold_records_revert_only_when_exemption_inserted() {
    // With no existing exemption, the scaffold adds one and records a
    // `SubmitTokenValidateExempt` revert so `autumn destroy` removes it.
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("autumn.toml"),
        "[security.submit_token]\nfield_name = \"_confirm\"\n",
    )
    .unwrap();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260712000000",
        &ScaffoldOptions {
            live_validation: true,
            ..Default::default()
        },
    )
    .unwrap();

    let touches_toml = plan
        .actions
        .iter()
        .any(|a| a.path().ends_with("autumn.toml"));
    assert!(
        touches_toml,
        "an absent exemption must be inserted via a modify action"
    );
    let has_revert = plan.reverts.iter().any(|r| {
        matches!(
            r,
            Revert::SubmitTokenValidateExempt { plural, .. } if plural == "posts"
        )
    });
    assert!(
        has_revert,
        "inserting the exemption must record a SubmitTokenValidateExempt revert"
    );
}

#[test]
fn live_validation_scaffold_skips_revert_when_exemption_preexists() {
    // The exemption already exists (hand-added). Leave autumn.toml alone and record no revert,
    // or `autumn destroy` would delete a user-owned entry and re-guard the validation routes.
    let tmp = project_with_main(default_main());
    fs::write(
            tmp.path().join("autumn.toml"),
            "[security.submit_token]\nfield_name = \"_confirm\"\nexempt_paths = [\"/posts/validate\"]\n",
        )
        .unwrap();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260712000000",
        &ScaffoldOptions {
            live_validation: true,
            ..Default::default()
        },
    )
    .unwrap();

    let touches_toml = plan
        .actions
        .iter()
        .any(|a| a.path().ends_with("autumn.toml"));
    assert!(
        !touches_toml,
        "a preexisting exemption must not be re-modified"
    );
    let has_revert = plan
        .reverts
        .iter()
        .any(|r| matches!(r, Revert::SubmitTokenValidateExempt { .. }));
    assert!(
        !has_revert,
        "a preexisting, user-owned exemption must not be claimed via a revert"
    );
}

// ── bulk-select + delete-selected (issue #1312) ────────────────────────

/// The default `Post` field set used by the bulk-delete tests.
fn bulk_fields() -> Vec<String> {
    vec![
        "title:String".to_owned(),
        "body:Text".to_owned(),
        "published:bool".to_owned(),
    ]
}

/// Plan a `Post` scaffold with `options` and return its routes file source.
fn bulk_routes(options: &ScaffoldOptions) -> String {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &bulk_fields(),
        "20260427000000",
        options,
    )
    .unwrap();
    action_contents(&plan, "src/routes/posts.rs")
}

/// The default (non-live, non-sharded) `Post` scaffold's routes source.
fn bulk_routes_default() -> String {
    bulk_routes(&ScaffoldOptions::default())
}

/// Slice out the body of a named `pub async fn` handler in a routes file:
/// everything from its signature up to the next top-level `pub async fn`.
fn handler_slice<'a>(routes: &'a str, name: &str) -> &'a str {
    let needle = format!("pub async fn {name}(");
    let start = routes.find(&needle).unwrap_or_else(|| {
        panic!("routes file must emit `{needle}`:\n{routes}");
    });
    let rest = &routes[start + needle.len()..];
    rest.split("pub async fn ").next().unwrap_or(rest)
}

#[test]
fn index_wraps_list_in_bulk_delete_form() {
    let routes = bulk_routes_default();
    assert!(routes.contains("bulk_actions_form("), "{routes}");
    assert!(routes.contains("paths::bulk_delete()"), "{routes}");
    let index = handler_slice(&routes, "index");
    let form_at = index
        .find("bulk_actions_form(")
        .unwrap_or_else(|| panic!("index must wrap its list in the bulk form:\n{index}"));
    let table_at = index
        .find("data_table(")
        .unwrap_or_else(|| panic!("index must still render the data_table:\n{index}"));
    assert!(
        form_at < table_at,
        "the bulk form must wrap the data_table, not follow it:\n{index}"
    );
}

#[test]
fn index_prepends_bulk_select_checkbox_column() {
    let routes = bulk_routes_default();
    let index = handler_slice(&routes, "index");
    assert!(index.contains("columns.insert(0,"), "{index}");
    assert!(index.contains("bulk_select_checkbox("), "{index}");
}

#[test]
fn index_handler_takes_csrf_for_bulk_form() {
    let routes = bulk_routes_default();
    let index = handler_slice(&routes, "index");
    assert!(index.contains("csrf: Option<CsrfToken>"), "{index}");
    assert!(
        index.contains("csrf_field: Option<CsrfFormField>"),
        "{index}"
    );
}

#[test]
fn bulk_delete_handler_is_secured_and_routed() {
    let routes = bulk_routes_default();
    assert!(
        routes.contains("#[secured]\n#[post(\"/posts/bulk_delete\")]"),
        "the bulk delete route must be #[secured]: {routes}"
    );
    assert!(routes.contains("pub async fn bulk_delete("), "{routes}");
}

#[test]
fn bulk_delete_body_extractor_is_last() {
    let routes = bulk_routes_default();
    let bulk = handler_slice(&routes, "bulk_delete");
    // Parameter list: everything up to the closing `)` of the signature.
    let Some((params, _)) = bulk.split_once("\n)") else {
        panic!("bulk_delete must have a parameter list:\n{bulk}");
    };
    assert!(params.contains("flash: Flash,"), "{params}");
    let last = params
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or_else(|| panic!("bulk_delete must take parameters:\n{params}"));
    // axum requires the body-consuming extractor to be the final argument.
    assert!(
        last.starts_with("body:") && last.contains("Bytes"),
        "the Bytes body extractor must be the last parameter, got `{last}`:\n{params}"
    );
}

#[test]
fn bulk_delete_calls_delete_many() {
    let routes = bulk_routes_default();
    let bulk = handler_slice(&routes, "bulk_delete");
    assert!(bulk.contains(".delete_many(&"), "{bulk}");
    assert!(
        !bulk.contains("diesel::delete"),
        "bulk delete must route through the repository, not a raw diesel::delete: {bulk}"
    );
    assert!(
        !bulk.contains("deleted_at.eq("),
        "bulk delete must not hand-roll the soft-delete update: {bulk}"
    );
}

/// The handler must not hold the extracted `Db` across `delete_many`,
/// which checks out a *second* connection from the same primary pool.
/// Holding both stalls every bulk delete on a pool of one and deadlocks
/// larger pools once enough requests are in the handler together.
#[test]
fn bulk_delete_releases_db_before_delete_many() {
    let owner_scoped = {
        // An owner column (`user_id`) turns on the policy/authorize wiring,
        // which adds work between the load and the delete.
        let tmp = project_with_main(default_main());
        let plan = plan_scaffold(
            tmp.path(),
            "Post",
            &["title:String".into(), "user_id:i64".into()],
            "20260427000000",
        )
        .unwrap();
        action_contents(&plan, "src/routes/posts.rs")
    };
    let soft_deleted = bulk_routes(&ScaffoldOptions {
        model: ModelOptions {
            soft_delete: true,
            ..Default::default()
        },
        ..Default::default()
    });
    for routes in [bulk_routes_default(), owner_scoped, soft_deleted] {
        let bulk = handler_slice(&routes, "bulk_delete");
        let drop_at = bulk
            .find("drop(db);")
            .unwrap_or_else(|| panic!("bulk delete must release its Db:\n{bulk}"));
        let load_at = bulk
            .find(".load(&mut *db)")
            .unwrap_or_else(|| panic!("bulk delete must load the rows:\n{bulk}"));
        let delete_at = bulk
            .find(".delete_many(&")
            .unwrap_or_else(|| panic!("bulk delete must call delete_many:\n{bulk}"));
        assert!(
            load_at < drop_at && drop_at < delete_at,
            "the Db must be dropped after the load and before delete_many:\n{bulk}"
        );
    }
}

#[test]
fn bulk_delete_never_returns_bad_request() {
    let routes = bulk_routes_default();
    let bulk = handler_slice(&routes, "bulk_delete");
    assert!(
        !bulk.contains("bad_request"),
        "an empty or malformed selection must never 400: {bulk}"
    );
    assert!(
        !bulk.contains("StatusCode::BAD_REQUEST"),
        "an empty or malformed selection must never 400: {bulk}"
    );
}

#[test]
fn bulk_delete_empty_selection_redirects_without_deleting() {
    let routes = bulk_routes_default();
    let bulk = handler_slice(&routes, "bulk_delete");
    assert!(bulk.contains("is_empty()"), "{bulk}");
    let redirect_at = bulk
        .find("Redirect::to(&paths::index())")
        .unwrap_or_else(|| panic!("empty selection must redirect to the index:\n{bulk}"));
    let delete_at = bulk
        .find(".delete_many(&")
        .unwrap_or_else(|| panic!("bulk delete must call delete_many:\n{bulk}"));
    assert!(
        redirect_at < delete_at,
        "the empty-selection early return must precede the delete:\n{bulk}"
    );
}

/// Issue #3394: the ids decode into a `Vec<i64>` field through the
/// framework form decoder. No generated parser remains.
#[test]
fn bulk_selection_is_a_vec_field_that_accepts_bracket_form() {
    let routes = bulk_routes_default();
    assert!(!routes.contains("parse_bulk_ids"), "{routes}");
    let Some((_, rest)) = routes.split_once("struct BulkSelection") else {
        panic!("routes must emit a BulkSelection form struct:\n{routes}");
    };
    let selection = rest.split("\n}").next().unwrap_or(rest);
    assert!(selection.contains("ids: Vec<i64>"), "{selection}");
    assert!(selection.contains("alias = \"ids[]\""), "{selection}");
    assert!(selection.contains("default"), "{selection}");
    let bulk = handler_slice(&routes, "bulk_delete");
    assert!(
        bulk.contains("autumn_web::form::from_urlencoded::<BulkSelection>(&body)"),
        "{bulk}"
    );
}

/// A crafted POST can carry as many distinct ids as the body limit
/// allows. Dedup must stay O(1) per value — a `Vec::contains` scan would
/// make it Θ(n²) and let a small request burn real CPU before the handler
/// reaches the database.
#[test]
fn bulk_selection_dedupes_in_linear_time() {
    let routes = bulk_routes_default();
    let bulk = handler_slice(&routes, "bulk_delete");
    assert!(
        bulk.contains("HashSet") && bulk.contains("seen.insert("),
        "dedup must go through a hash set, not a linear scan: {bulk}"
    );
    assert!(
        !bulk.contains("ids.contains(&"),
        "a per-value Vec::contains scan makes dedup quadratic: {bulk}"
    );
}

/// A malformed or repeated-scalar body flashes and redirects. It never
/// 400s (see `bulk_delete_never_returns_bad_request`).
#[test]
fn bulk_delete_malformed_selection_flashes_and_redirects() {
    let routes = bulk_routes_default();
    let bulk = handler_slice(&routes, "bulk_delete");
    let decode_at = bulk
        .find("from_urlencoded::<BulkSelection>")
        .unwrap_or_else(|| panic!("bulk delete must decode a BulkSelection:\n{bulk}"));
    let after = &bulk[decode_at..];
    let else_at = after
        .find("else {")
        .unwrap_or_else(|| panic!("a decode failure must take an else branch:\n{bulk}"));
    let branch = &after[else_at..];
    assert!(branch.contains("flash"), "{branch}");
    assert!(branch.contains("Redirect::to(&paths::index())"), "{branch}");
    assert!(bulk.contains("not a valid selection"), "{bulk}");
}

#[test]
fn bulk_delete_authorizes_each_selected_row() {
    // An owner column (`user_id`) turns on the policy/authorize wiring.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "user_id:i64".into()],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    let bulk = handler_slice(&routes, "bulk_delete");
    assert!(
        bulk.contains("for "),
        "authorization must run per row: {bulk}"
    );
    assert!(bulk.contains("authorize::<Post>("), "{bulk}");
    assert!(bulk.contains("\"delete\""), "{bulk}");
}

#[test]
fn bulk_delete_soft_delete_filters_already_deleted() {
    let routes = bulk_routes(&ScaffoldOptions {
        model: ModelOptions {
            soft_delete: true,
            ..Default::default()
        },
        ..Default::default()
    });
    let bulk = handler_slice(&routes, "bulk_delete");
    assert!(
        bulk.contains("deleted_at.is_null()"),
        "the soft-delete SELECT must skip already-deleted rows: {bulk}"
    );
}

#[test]
fn bulk_delete_omitted_for_live_variant() {
    let routes = bulk_routes(&ScaffoldOptions {
        live: true,
        ..Default::default()
    });
    assert!(!routes.contains("bulk_delete"), "{routes}");
    assert!(!routes.contains("bulk_actions_form"), "{routes}");
}

#[test]
fn bulk_delete_omitted_for_live_validation_variant() {
    let routes = bulk_routes(&ScaffoldOptions {
        live_validation: true,
        ..Default::default()
    });
    assert!(!routes.contains("bulk_delete"), "{routes}");
    assert!(!routes.contains("bulk_actions_form"), "{routes}");
}

#[test]
fn bulk_delete_omitted_for_sharded_variant() {
    let routes = bulk_routes(&ScaffoldOptions {
        model: ModelOptions {
            sharded: true,
            shard_key: Some("title".to_owned()),
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(!routes.contains("bulk_delete"), "{routes}");
    assert!(!routes.contains("bulk_actions_form"), "{routes}");
}

#[test]
fn paths_macro_includes_bulk_delete() {
    let routes = bulk_routes_default();
    let Some((paths_block, _)) = routes
        .split_once("autumn_web::paths![")
        .and_then(|(_, rest)| rest.split_once("];"))
    else {
        panic!("routes must emit an autumn_web::paths! block:\n{routes}");
    };
    assert!(
        paths_block.contains("bulk_delete"),
        "paths! must export bulk_delete so paths::bulk_delete() resolves: {paths_block}"
    );
}

#[test]
fn main_rs_registers_bulk_delete_after_destroy() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &bulk_fields(), "20260427000000").unwrap();
    let main = action_contents(&plan, "src/main.rs");
    assert!(main.contains("routes::posts::bulk_delete"), "{main}");
    let destroy_at = main
        .find("routes::posts::destroy")
        .unwrap_or_else(|| panic!("main.rs must mount destroy:\n{main}"));
    let bulk_at = main
        .find("routes::posts::bulk_delete")
        .unwrap_or_else(|| panic!("main.rs must mount bulk_delete:\n{main}"));
    assert!(
        destroy_at < bulk_at,
        "bulk_delete must be registered immediately after destroy:\n{main}"
    );
}

#[test]
fn write_path_test_covers_bulk_delete() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(tmp.path(), "Post", &bulk_fields(), "20260427000000").unwrap();
    let test_file = action_contents(&plan, "tests/post.rs");
    assert!(test_file.contains("/posts/bulk_delete"), "{test_file}");
    assert!(test_file.contains("ids=1&ids=2"), "{test_file}");
    assert!(
        test_file.contains("0 row(s)"),
        "the bulk delete must be observed to remove both rows: {test_file}"
    );
    // The empty-selection case is a 303 no-op, not a 400.
    let Some((_, bulk_section)) = test_file.split_once("/posts/bulk_delete") else {
        panic!("write-path test must exercise bulk_delete:\n{test_file}");
    };
    assert!(
        bulk_section.contains(".form(\"\")") || bulk_section.contains("ids="),
        "an empty-ids POST must be exercised: {bulk_section}"
    );
    assert!(
        bulk_section.contains("assert_status(303)"),
        "the empty-ids POST must still redirect with 303: {bulk_section}"
    );
    assert!(
        !bulk_section.contains("assert_status(400)"),
        "an empty selection must never 400: {bulk_section}"
    );
}

#[test]
fn live_scaffold_output_contains_no_bulk_artifacts() {
    let routes = bulk_routes(&ScaffoldOptions {
        live: true,
        ..Default::default()
    });
    for needle in ["bulk", "bulk_actions", "ids[]"] {
        assert!(
            !routes.contains(needle),
            "the --live scaffold must carry no `{needle}` artifact: {routes}"
        );
    }
}

// ── optimistic locking on the edit form (issue #1318) ───────────────────
//
// A scaffold whose field set declares `lock_version` must carry the version
// through the edit form and guard the UPDATE with it, so two concurrent
// editors get a 409 re-render instead of silently clobbering each other.

/// A slug column token, held in a const so its `{from:title}` braces never
/// sit inside a macro invocation (clippy reads them as a format argument).
const SLUG_COL: &str = "slug:slug{from:title}";

/// The `Post` scaffold field list with a `lock_version` column.
fn lock_fields() -> Vec<String> {
    vec!["title:String".into(), "lock_version:i32".into()]
}

fn lock_plan(options: &ScaffoldOptions) -> Result<Plan, GenerateError> {
    let tmp = project_with_main(default_main());
    // Planning reads every file up front, so `tmp` can drop before the caller reads the plan.
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &lock_fields(),
        "20260427000000",
        options,
    );
    drop(tmp);
    plan
}

/// The routes source of a default `Post` scaffold carrying `lock_version`.
fn lock_routes() -> String {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &lock_fields(),
        "20260427000000",
        &ScaffoldOptions::default(),
    )
    .unwrap();
    action_contents(&plan, "src/routes/posts.rs")
}

#[test]
fn lock_version_edit_form_renders_hidden_version_input() {
    // The edit form sends back the version the user was editing.
    let routes = lock_routes();
    assert!(
        routes.contains("name=\"lock_version\""),
        "edit form must render a hidden lock_version input: {routes}"
    );
    let edit = handler_slice(&routes, "edit_form");
    assert!(
        edit.contains("row.lock_version"),
        "edit_form must seed the hidden input from the loaded row: {edit}"
    );
    // The create form must NOT carry it: a new row has no version yet.
    let new_form = handler_slice(&routes, "new_form");
    assert!(
        !new_form.contains("lock_version"),
        "new_form must not carry a lock_version: {new_form}"
    );
}

#[test]
fn lock_version_is_excluded_from_the_editable_form_struct() {
    // The version must not render as a text box or be settable through the ordinary column
    // path.
    let routes = lock_routes();
    assert!(
        !routes.contains("pub lock_version: i32,\n}"),
        "lock_version must not be a PostForm column: {routes}"
    );
    assert!(
        !routes.contains("posts::lock_version.eq(new.lock_version"),
        "lock_version must not be set from the submitted form value: {routes}"
    );
}

#[test]
fn lock_version_update_guards_the_write_and_bumps_the_version() {
    // One UPDATE checks `lock_version = $expected` and bumps it, so the check and the bump are
    // atomic.
    let routes = lock_routes();
    let update = handler_slice(&routes, "update");
    assert!(
        update.contains("posts::lock_version.eq(expected_lock_version)"),
        "the UPDATE must be guarded by the expected version: {update}"
    );
    assert!(
        update.contains("posts::lock_version.eq(posts::lock_version + 1)"),
        "a successful UPDATE must increment the version: {update}"
    );
    assert!(
        routes.contains("fn parse_lock_version("),
        "the routes file must parse the submitted version out of the body: {routes}"
    );
}

#[test]
fn lock_version_parser_survives_a_colliding_security_field_name() {
    // An app may name its CSRF or submit-token field `lock_version`, and those inputs come
    // first in the body. Taking the first pair would parse a UUID and 400 every update, so the
    // parser takes the first pair that parses.
    let routes = lock_routes();
    assert!(
        routes.contains(".filter(|(key, _)| key == \"lock_version\")")
            && routes.contains(".find_map(|(_, value)| value.parse::<i32>().ok())"),
        "the parser must scan every lock_version pair, not stop at the first: {routes}"
    );
    assert!(
        !routes.contains(".find(|(key, _)| key == \"lock_version\")"),
        "a first-match-wins parse is the collision bug: {routes}"
    );
}

#[test]
fn lock_version_conflict_rerenders_the_edit_form_at_409() {
    // A stale submit re-renders the edit form at 409 with the submitted values and a banner,
    // distinct from a missing row (404).
    let routes = lock_routes();
    let update = handler_slice(&routes, "update");
    assert!(
        update.contains("StatusCode::CONFLICT"),
        "a stale submit must respond 409: {update}"
    );
    assert!(
        update.contains("lock_conflict"),
        "the 409 branch must flag the shared edit body to show the banner: {update}"
    );
    assert!(
        update.contains("not_found_msg"),
        "a genuinely missing row must still be a 404, not a 409: {update}"
    );
    assert!(
        routes.contains("changed by someone else"),
        "the re-rendered form must carry an inline conflict banner: {routes}"
    );
    assert!(
        routes.contains("role=\"alert\""),
        "the banner must be announced to assistive tech: {routes}"
    );
}

#[test]
fn a_re_read_row_is_re_authorized_before_it_is_used() {
    // Both guarded writes re-read the row when they match zero. The earlier policy check saw
    // the stale snapshot, and a record policy can depend on mutable row data (the owner policy
    // does), so the re-read row must be re-authorized before it is rendered or read.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "user:references".into(),
            "status:String:states(draft->published)".into(),
            "lock_version:i32".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    let needle = "authorize::<Post>(&state, &session, \"update\", &current)";

    // The transition path renders the whole row, so this is the sharp case.
    let transition = handler_slice(&routes, "transition_status");
    let conflict_at = transition
        .find("if updated == 0")
        .expect("transition conflict branch");
    assert!(
        transition[conflict_at..].contains(needle),
        "the transition 409 must re-authorize before rendering: {transition}"
    );
    let reauthz_at = conflict_at + transition[conflict_at..].find(needle).unwrap();
    let render_at = transition[conflict_at..]
        .find("show_view(")
        .map(|i| conflict_at + i)
        .expect("show_view in the conflict branch");
    assert!(
        reauthz_at < render_at,
        "the check must come BEFORE the render: {transition}"
    );

    // The update path only carries the version across, but re-checks for the same reason.
    let update = handler_slice(&routes, "update");
    let uconflict = update
        .find("if updated == 0")
        .expect("update conflict branch");
    assert!(
        update[uconflict..].contains(needle),
        "the update 409 must re-authorize the re-read row: {update}"
    );
}

#[test]
fn a_no_policy_scaffold_emits_no_conflict_reauthorization() {
    // Nothing to re-check without a policy, and the emitted branch must not
    // reference a `state`/`session` the handler never took.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &lock_fields(),
        "20260427000000",
        &ScaffoldOptions {
            no_policy: true,
            ..Default::default()
        },
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        !routes.contains("authorize::<Post>"),
        "a --no-policy scaffold must emit no authorize calls: {routes}"
    );
    assert!(
        handler_slice(&routes, "update").contains("StatusCode::CONFLICT"),
        "the 409 branch is still emitted: {routes}"
    );
}

#[test]
fn lock_version_conflict_rerender_carries_the_fresh_version() {
    // Re-rendering with the stale version would conflict forever. The 409 carries the current
    // version, so a second Save applies the user's values on top of the newer row.
    let routes = lock_routes();
    let update = handler_slice(&routes, "update");
    assert!(
        update.contains("let lock_version_value = current.lock_version;"),
        "the 409 re-render must carry the freshly-read version: {update}"
    );
}

#[test]
fn lock_version_scaffold_emits_a_stale_write_smoke_test() {
    // The generated suite checks that a stale submit gets a 409 and leaves the row untouched,
    // and a fresh submit succeeds and bumps the version.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &lock_fields(),
        "20260427000000",
        &ScaffoldOptions::default(),
    )
    .unwrap();
    let test_file = action_contents(&plan, "tests/post.rs");
    assert!(
        test_file.contains("async fn posts_optimistic_lock_conflict()"),
        "an optimistic-lock write-path test must be emitted: {test_file}"
    );
    assert!(
        test_file.contains("assert_status(409)"),
        "the stale submit must assert a 409: {test_file}"
    );
    assert!(
        test_file.contains("assert_status(303)"),
        "the fresh submit must still redirect: {test_file}"
    );
}

#[test]
fn scaffold_without_lock_version_carries_no_locking_artifacts() {
    let routes = bulk_routes_default();
    for needle in [
        "lock_version",
        "lock_conflict",
        "CONFLICT",
        "changed by someone else",
    ] {
        assert!(
            !routes.contains(needle),
            "a scaffold with no lock_version column must carry no `{needle}`: {routes}"
        );
    }
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    let test_file = action_contents(&plan, "tests/post.rs");
    assert!(
        !test_file.contains("lock_version"),
        "the generated test suite must carry no locking artifacts: {test_file}"
    );
}

#[test]
fn lock_version_is_refused_on_variants_whose_update_path_is_not_wired() {
    // `--live`/`--sharded` write through the repository extractor and attachments write after a
    // multipart save. None use the guarded statement, so the lock would be silently ignored.
    for (label, options) in [
        (
            "--live",
            ScaffoldOptions {
                live: true,
                ..Default::default()
            },
        ),
        (
            "--sharded",
            ScaffoldOptions {
                model: ModelOptions {
                    sharded: true,
                    shard_key: Some("title".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
    ] {
        let err = lock_plan(&options).expect_err("{label} + lock_version must be refused");
        let msg = format!("{err}");
        assert!(
            msg.contains("lock_version"),
            "the {label} refusal must name lock_version: {msg}"
        );
    }
}

#[test]
fn api_scaffolds_are_exempt_from_every_variant_gate() {
    // `--api` emits no routes file, so no HTML variant can disagree with the guarded update;
    // the model attribute still conflict-checks the JSON update. `--api` still gets the
    // empty-insert-struct guard, since every variant emits `New{Model}`.
    for (label, cols, options) in [
        (
            "--api --live",
            vec!["title:String".to_owned(), "lock_version:i32".to_owned()],
            ScaffoldOptions {
                api: true,
                live: true,
                ..Default::default()
            },
        ),
        (
            "--api --sharded",
            vec!["title:String".to_owned(), "lock_version:i32".to_owned()],
            ScaffoldOptions {
                api: true,
                model: ModelOptions {
                    sharded: true,
                    shard_key: Some("title".to_owned()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        (
            "--api + attachment",
            vec![
                "title:String".to_owned(),
                "cover:Attachment".to_owned(),
                "lock_version:i32".to_owned(),
            ],
            ScaffoldOptions {
                api: true,
                ..Default::default()
            },
        ),
    ] {
        let tmp = project_with_main(default_main());
        let plan =
            plan_scaffold_with_options(tmp.path(), "Post", &cols, "20260427000000", &options);
        assert!(
            plan.is_ok(),
            "{label} + lock_version must still generate: {:?}",
            plan.err()
        );
    }
}

#[test]
fn destroying_a_legacy_lock_version_scaffold_is_never_blocked_by_the_new_gates() {
    // A scaffold generated before these refusals must stay removable. `destroy` recomputes the
    // plan, so a refusal here would fire before `Plan::revert` sees `--force` and strand the
    // files.
    for (label, cols, options) in [
        (
            "--live",
            lock_fields(),
            ScaffoldOptions {
                live: true,
                ..Default::default()
            },
        ),
        (
            "--sharded",
            lock_fields(),
            ScaffoldOptions {
                model: ModelOptions {
                    sharded: true,
                    shard_key: Some("title".to_owned()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        (
            "slug",
            vec![
                "title:String".to_owned(),
                SLUG_COL.to_owned(),
                "lock_version:i32".to_owned(),
            ],
            ScaffoldOptions::default(),
        ),
        (
            "attachment",
            vec![
                "title:String".to_owned(),
                "cover:Attachment".to_owned(),
                "lock_version:i32".to_owned(),
            ],
            ScaffoldOptions::default(),
        ),
    ] {
        let tmp = project_with_main(default_main());
        let plan = plan_scaffold_with_options_for_revert(
            tmp.path(),
            "Post",
            &cols,
            "20260427000000",
            &options,
        );
        assert!(
            plan.is_ok(),
            "destroying a legacy {label} + lock_version scaffold must plan: {:?}",
            plan.err()
        );
    }
}

#[test]
fn lock_version_is_refused_alongside_a_slug_column() {
    // A slug scaffold updates by slug. Rename a slug, let a new row (version 0) claim the old
    // value, and a stale submit would overwrite that unrelated row and report success.
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "slug:slug{from:title}".into(),
            "lock_version:i32".into(),
        ],
        "20260427000000",
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("lock_version") && msg.contains("slug"),
        "the refusal must name both columns: {msg}"
    );
}

#[test]
fn lock_version_scaffold_with_no_insertable_columns_is_refused() {
    // Two columns are declared, but `--default` drops `title` and `#[lock_version]` drops the
    // version, leaving `NewPost` empty and not `Insertable`. Counting declared columns would
    // miss it.
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                defaults: vec!["title=x".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("no insertable columns") && msg.contains("NewPost"),
        "got: {msg}"
    );
}

#[test]
fn lock_version_cannot_be_the_only_column() {
    // The column is DB-managed, so a scaffold of only `lock_version` would emit an empty
    // `NewPost`, which is not `Insertable`.
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &["lock_version:i32".into()],
        "20260427000000",
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("no insertable columns") && msg.contains("NewPost"),
        "the refusal must explain why one column is not enough: {msg}"
    );
}

#[test]
fn state_transition_is_a_compare_and_swap_on_the_version() {
    // A transition loads the row, checks the edge from the state it read, then writes. Without
    // the version in the WHERE, two concurrent transitions out of one state both pass and the
    // second overwrites the first.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "status:String:states(draft->published)".into(),
            "lock_version:i32".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    let transition = handler_slice(&routes, "transition_status");
    assert!(
        transition.contains(".filter(posts::lock_version.eq(row.lock_version))"),
        "the transition write must be guarded by the version it read: {transition}"
    );
    assert!(
        transition.contains("if updated == 0") && transition.contains("StatusCode::CONFLICT"),
        "a lost transition race must 409, not report success: {transition}"
    );
    assert!(
        transition.contains("changed by someone else"),
        "the 409 must explain itself: {transition}"
    );
    // Zero rows means the version moved or the row was deleted. Re-read to tell them apart, as
    // `update` does, so a concurrent delete 404s.
    assert!(
        transition.contains(".optional()?") && transition.contains("not_found_msg"),
        "a concurrent delete must 404, not 409: {transition}"
    );
    // And the 409 shows the row as it now stands, not this request's stale
    // snapshot — the legal transitions may have changed.
    assert!(
        transition.contains("&current,"),
        "the 409 must render the re-read row: {transition}"
    );
}

#[test]
fn state_transition_bumps_the_lock_version() {
    // The bump makes the transition visible to version guards, so an edit form that predates it
    // gets a conflict instead of saving over it.
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "status:String:states(draft->published)".into(),
            "lock_version:i32".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    let transition = handler_slice(&routes, "transition_status");
    assert!(
        transition.contains("posts::lock_version.eq(posts::lock_version + 1)"),
        "the transition write must bump the version: {transition}"
    );
}

#[test]
fn lock_version_hidden_input_is_prepended_after_the_submit_token() {
    // `prepend` renders in call order, and `SubmitTokenLayer` only scans the
    // body's first chunk (issue #1360) — so the token must still be the
    // first field, with the version input behind it.
    let routes = lock_routes();
    let token_at = routes
        .find("form = form.prepend(submit_token_input(")
        .expect("submit token prepend");
    let lock_at = routes
        .find("input type=\"hidden\" name=\"lock_version\" value=(version);")
        .expect("lock version prepend");
    assert!(
        token_at < lock_at,
        "the submit token must be prepended before the lock version:\n{routes}"
    );
}

#[test]
fn lock_version_is_refused_alongside_attachment_fields() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold(
        tmp.path(),
        "Post",
        &[
            "title:String".into(),
            "cover:attachment".into(),
            "lock_version:i32".into(),
        ],
        "20260427000000",
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("lock_version"), "got: {msg}");
}

// ── `--belongs-to` parent/child nesting (issue #1323) ──────────────────

/// A project whose `Post` parent has already been scaffolded, so
/// `src/routes/posts.rs` exists for the child's `--belongs-to` injection.
/// Returns the temp project plus the parent plan (already executed on disk).
fn project_with_scaffolded_parent() -> TempDir {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\n\n\
             [dependencies]\n\
             autumn-web = \"0.6.0\"\n\
             maud = { version = \"0.27\", features = [\"axum\"] }\n\
             diesel_migrations = \"2\"\n\n\
             [dev-dependencies]\n\
             tokio = { version = \"1\", features = [\"rt\", \"macros\"] }\n",
    )
    .unwrap();
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    tmp
}

fn belongs_to_options() -> ScaffoldOptions {
    ScaffoldOptions {
        belongs_to: Some("Post".to_owned()),
        ..ScaffoldOptions::default()
    }
}

/// Plan a `Comment body:Text post:references --belongs-to Post` scaffold
/// against a project whose `Post` parent is already scaffolded.
fn nested_comment_plan(tmp: &TempDir) -> Plan {
    plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap()
}

// ── #1325 `--counter-cache` ───────────────────────────────────────────

fn counter_cache_options() -> ScaffoldOptions {
    ScaffoldOptions {
        counter_cache: true,
        ..belongs_to_options()
    }
}

fn counter_cached_comment_plan(tmp: &TempDir) -> Plan {
    plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &counter_cache_options(),
    )
    .unwrap()
}

#[test]
fn counter_cache_emits_a_not_null_zero_default_column_on_the_parent() {
    let tmp = project_with_scaffolded_parent();
    let plan = counter_cached_comment_plan(&tmp);
    let up = action_contents(
        &plan,
        "migrations/202604280000001_add_comment_count_to_posts/up.sql",
    );
    assert!(
        up.contains("ALTER TABLE posts ADD COLUMN comment_count BIGINT NOT NULL DEFAULT 0;"),
        "the counter column must be NOT NULL with a 0 default (the maintenance \
             is `c = c + 1`, and NULL + 1 is NULL): {up}"
    );
    let down = action_contents(
        &plan,
        "migrations/202604280000001_add_comment_count_to_posts/down.sql",
    );
    assert!(
        down.contains("ALTER TABLE posts DROP COLUMN comment_count;"),
        "{down}"
    );
}

#[test]
fn counter_cache_opts_the_generated_child_model_in() {
    let tmp = project_with_scaffolded_parent();
    let plan = counter_cached_comment_plan(&tmp);
    let model = action_contents(&plan, "src/models/comment.rs");
    assert!(
        model.contains("#[belongs_to(Post, counter_cache)]"),
        "the child model must carry the attribute that drives the maintenance: {model}"
    );
    // `#[belongs_to(...)]` is a helper attribute only `#[autumn_web::model]`'s expansion
    // understands, so it must sit below `#[model]`; above it, `cargo check` fails with
    // `cannot find attribute belongs_to` (#2431). A substring check alone misses the order.
    let model_pos = model
        .find("#[autumn_web::model]")
        .expect("model attribute present");
    let belongs_to_pos = model
        .find("#[belongs_to(Post, counter_cache)]")
        .expect("belongs_to attribute present");
    assert!(
        model_pos < belongs_to_pos,
        "#[belongs_to] must be emitted below #[autumn_web::model], not above it: {model}"
    );
}

#[test]
fn counter_cache_tells_the_author_about_the_parent_side_lines() {
    let tmp = project_with_scaffolded_parent();
    let plan = counter_cached_comment_plan(&tmp);
    let warning = plan
        .warnings
        .iter()
        .find(|w| w.contains("--counter-cache"))
        .expect("the parent-side lines must be surfaced");
    assert!(warning.contains("comment_count -> Int8,"), "{warning}");
    assert!(warning.contains("pub comment_count: i64,"), "{warning}");
}

#[test]
fn counter_cache_survives_a_force_regeneration_without_stacking_attributes_or_imports() {
    // `--counter-cache` is typed once; a later `generate … --force` must not stack a second
    // `#[belongs_to]` or `use` onto the model. The parent-side warning is not persisted, so it
    // must appear on every run.
    let tmp = project_with_scaffolded_parent();
    counter_cached_comment_plan(&tmp)
        .execute(Flags::default())
        .unwrap();

    let regen = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &counter_cache_options(),
    )
    .unwrap();

    let model = action_contents(&regen, "src/models/comment.rs");
    assert_eq!(
        model.matches("#[belongs_to(Post, counter_cache)]").count(),
        1,
        "a --force regeneration must not stack the attribute: {model}"
    );
    assert_eq!(
        model.matches("use crate::schema::posts;").count(),
        1,
        "a --force regeneration must not stack the schema import: {model}"
    );
    assert_eq!(
        model.matches("use crate::models::post::Post;").count(),
        1,
        "a --force regeneration must not stack the model import: {model}"
    );
    assert!(
        regen.warnings.iter().any(|w| w.contains("--counter-cache")),
        "the parent-side lines must still be surfaced on a regeneration"
    );
}

#[test]
fn counter_cache_without_belongs_to_is_refused() {
    let tmp = project_with_scaffolded_parent();
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &ScaffoldOptions {
            counter_cache: true,
            ..ScaffoldOptions::default()
        },
    )
    .expect_err("--counter-cache alone is meaningless");
    assert!(
        format!("{err}").contains("--belongs-to"),
        "the error must name the flag it needs: {err}"
    );
}

#[test]
fn a_plain_belongs_to_scaffold_emits_no_counter_column() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let paths = scaffold_paths(&plan);
    assert!(
        !paths
            .iter()
            .any(|p| p.contains("add_comment_count_to_posts")),
        "the flag is opt-in: {paths:?}"
    );
}

#[test]
fn the_counter_migration_is_on_the_revert_plan_too() {
    // `Plan::revert` finds removable migration directories from the plan's `Create` actions.
    // Without these, `autumn destroy scaffold` would leave the counter migration to add a
    // column to the parent on the next `migrate`.
    let tmp = project_with_scaffolded_parent();
    let plan = plan_scaffold_with_options_for_revert(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &counter_cache_options(),
    )
    .unwrap();
    let paths = scaffold_paths(&plan);
    for side in ["up.sql", "down.sql"] {
        let wanted = format!("migrations/202604280000001_add_comment_count_to_posts/{side}");
        assert!(
            paths.iter().any(|p| p == &wanted),
            "the revert plan must carry {wanted}: {paths:?}"
        );
    }
}

#[test]
fn belongs_to_emits_nested_read_and_create_routes() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(
        routes.contains("#[get(\"/posts/{post_id}/comments\", name = \"nested_index\")]"),
        "missing nested read route:\n{routes}"
    );
    assert!(
        routes.contains("#[post(\"/posts/{post_id}/comments\", name = \"nested_create\")]"),
        "missing nested create route:\n{routes}"
    );
    assert!(
        routes.contains("pub async fn nested_index("),
        "missing nested_index handler:\n{routes}"
    );
    assert!(
        routes.contains("pub async fn nested_create("),
        "missing nested_create handler:\n{routes}"
    );
}

#[test]
fn belongs_to_nested_list_filters_to_the_parent_and_paginates() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(
        routes.contains(".filter(comments::post_id.eq(post_id))"),
        "the child list must be scoped to the parent FK:\n{routes}"
    );
    // Paginated through the shipped `PageRequest`/`Page` primitives.
    assert!(routes.contains("page_req: PageRequest"), "{routes}");
    assert!(routes.contains(".limit(page_req.limit())"), "{routes}");
    assert!(routes.contains(".offset(page_req.offset())"), "{routes}");
    assert!(
        routes.contains("let page_data: Page<Comment> = Page::new(items, total, page_req);"),
        "{routes}"
    );
}

#[test]
fn belongs_to_nested_create_takes_the_fk_from_the_path_not_the_body() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    let create = routes
        .split("pub async fn nested_create(")
        .nth(1)
        .expect("nested_create handler");
    let overwrite = create
        .find("form.post_id = post_id.to_string();")
        .expect("nested_create must overwrite the FK from the path");
    let changeset = create
        .find("form.into_changeset()")
        .expect("nested_create must build a changeset");
    assert!(
        overwrite < changeset,
        "the path FK must be applied BEFORE validation so a body-supplied \
             post_id can never re-parent the child:\n{create}"
    );
}

#[test]
fn belongs_to_nested_create_is_secured_and_redirects_to_the_parent_show() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    let create = routes
        .split("/// `POST /posts/{post_id}/comments`")
        .nth(1)
        .expect("nested_create doc comment");
    assert!(
        create.starts_with(" — create one comment under its parent post.\n#[secured]\n"),
        "the nested mutation must carry #[secured] like the flat create:\n{create}"
    );
    assert!(
            create.contains(
                "Ok(autumn_web::Redirect::to(&crate::routes::posts::paths::show(*post_id)).into_response())"
            ),
            "PRG must redirect to the parent show:\n{create}"
        );
    assert!(
        create.contains("UNPROCESSABLE_ENTITY"),
        "an invalid submission must re-render at 422 with inline errors:\n{create}"
    );
}

#[test]
fn belongs_to_hides_the_parent_fk_from_the_nested_form() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(
        routes.contains("exclude_parent_fk: bool"),
        "the shared form helper must accept the nested-form exclusion flag:\n{routes}"
    );
    assert!(
        routes.contains("form = form.exclude(\"post_id\");"),
        "the nested form must drop the parent FK control:\n{routes}"
    );
    // The child's OWN create/edit forms keep the parent select (#1146).
    assert!(
            routes.contains("paths::create(), \"Create\", csrf.as_ref(), csrf_field.as_ref(), submit_token.as_ref(), submit_field.as_ref(), &post_id_options, false)"),
            "the flat create form must keep the parent select:\n{routes}"
        );
}

#[test]
fn belongs_to_child_show_links_back_to_its_parent() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(
            routes.contains(
                "(autumn_web::a11y::Link::new(crate::routes::posts::paths::show(row.post_id), \"Back to Post\"))"
            ),
            "the child show view must link back to its parent:\n{routes}"
        );
}

#[test]
fn belongs_to_child_rows_link_to_the_child_show_view() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    let section = routes
        .split("async fn children_section_with(")
        .nth(1)
        .expect("children_section_with helper");
    assert!(
        section.contains("autumn_web::a11y::Link::new(paths::show(row.id), \"Show\")"),
        "each child row must link to the child's own show view:\n{section}"
    );
    // The list reuses the shipped data_table widget.
    assert!(
        section.contains("autumn_web::widgets::data_table("),
        "{section}"
    );
}

#[test]
fn belongs_to_patches_the_parent_show_view_with_children_and_inline_form() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let parent = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        parent.contains("crate::routes::comments::children_section("),
        "the parent show must render its children section:\n{parent}"
    );
    assert!(
        parent.contains("(__autumn_children_comments) // autumn:nested:comments"),
        "the children section must be rendered inside the parent's markup:\n{parent}"
    );
    // Rendered above the "Back to list" furniture, i.e. inside the show body.
    let render_at = parent
        .find("(__autumn_children_comments) // autumn:nested:comments")
        .unwrap();
    let back_at = parent
        .find("(autumn_web::a11y::Link::new(paths::index(), \"Back to list\"))")
        .unwrap();
    assert!(render_at < back_at, "{parent}");
    // The extra extractors the inline form's CSRF/submit-token needs.
    assert!(
        parent.contains("__nested_csrf: Option<CsrfToken>"),
        "the parent show needs CSRF extractors for the inline create form:\n{parent}"
    );
    assert!(
        parent.contains("// autumn:nested-extractors"),
        "the signature edit must be marked for destroy:\n{parent}"
    );
}

#[test]
fn belongs_to_parent_injection_is_idempotent() {
    let tmp = project_with_scaffolded_parent();
    let first = nested_comment_plan(&tmp);
    first.execute(Flags::default()).unwrap();
    let after_first = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    let second = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap();
    second
        .execute(Flags {
            force: true,
            ..Flags::default()
        })
        .unwrap();
    let after_second = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert_eq!(
        after_first, after_second,
        "re-running the generator must not double-inject the parent-side section"
    );
    assert_eq!(
        after_second.matches("// autumn:nested:comments").count(),
        2,
        "exactly one binding line + one render line:\n{after_second}"
    );
}

#[test]
fn belongs_to_destroy_restores_the_parent_routes_file() {
    temp_env::with_vars(
        [
            ("AUTUMN_DATABASE__PRIMARY_URL", None::<&str>),
            ("AUTUMN_DATABASE__URL", None::<&str>),
            ("DATABASE_URL", None::<&str>),
        ],
        || {
            let tmp = project_with_scaffolded_parent();
            let parent_path = tmp.path().join("src/routes/posts.rs");
            let original = fs::read_to_string(&parent_path).unwrap();

            let plan = nested_comment_plan(&tmp);
            plan.execute(Flags::default()).unwrap();
            assert_ne!(fs::read_to_string(&parent_path).unwrap(), original);

            let revert = plan_scaffold_with_options_for_revert(
                tmp.path(),
                "Comment",
                &["body:Text".into(), "post:references".into()],
                "20260428000000",
                &belongs_to_options(),
            )
            .unwrap();
            revert.revert(Flags::default()).unwrap();
            assert_eq!(
                fs::read_to_string(&parent_path).unwrap(),
                original,
                "destroy must cleanly reverse the parent-side edits"
            );
        },
    );
}

#[test]
fn belongs_to_registers_the_nested_routes_in_main() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let main = action_contents(&plan, "src/main.rs");
    assert!(main.contains("routes::comments::nested_index"), "{main}");
    assert!(main.contains("routes::comments::nested_create"), "{main}");
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(routes.contains("    nested_index,\n"), "{routes}");
    assert!(routes.contains("    nested_create,\n"), "{routes}");
}

#[test]
fn belongs_to_generated_test_asserts_cross_parent_isolation() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let test = action_contents(&plan, "tests/comment.rs");
    assert!(
        test.contains("async fn comments_nested_under_parent()"),
        "missing the generated nested write-path test:\n{test}"
    );
    assert!(
        test.contains("a child must not appear under a different parent"),
        "the test must assert the child is absent under a different parent:\n{test}"
    );
    // create child under parent → appears under that parent …
    assert!(test.contains("/posts/1/comments"), "{test}");
    // … and does NOT appear under a different parent.
    assert!(test.contains("/posts/2/comments"), "{test}");
}

#[test]
fn belongs_to_marks_the_fk_form_field_serde_default() {
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(
        routes.contains("    #[serde(default)]\n    pub post_id: String,"),
        "the nested form omits the FK control, so its decode must tolerate \
             an absent field:\n{routes}"
    );
}

#[test]
fn belongs_to_requires_a_matching_references_field() {
    let tmp = project_with_scaffolded_parent();
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into()],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("post:references"), "got: {msg}");
}

#[test]
fn belongs_to_requires_the_parent_to_be_scaffolded_first() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("src/routes/posts.rs"), "got: {msg}");
}

#[test]
fn belongs_to_is_refused_for_unsupported_scaffold_variants() {
    for (label, mutate) in [
        (
            "--api",
            (|o: &mut ScaffoldOptions| o.api = true) as fn(&mut ScaffoldOptions),
        ),
        ("--live", |o: &mut ScaffoldOptions| o.live = true),
        ("--live-validation", |o: &mut ScaffoldOptions| {
            o.live_validation = true;
        }),
        ("--sharded", |o: &mut ScaffoldOptions| {
            o.model.sharded = true;
        }),
    ] {
        let tmp = project_with_scaffolded_parent();
        let mut options = belongs_to_options();
        mutate(&mut options);
        let err = plan_scaffold_with_options(
            tmp.path(),
            "Comment",
            &["body:Text".into(), "post:references".into()],
            "20260428000000",
            &options,
        )
        .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("--belongs-to") && msg.contains(label),
            "{label} must be refused with an actionable message; got: {msg}"
        );
    }
}

#[test]
fn belongs_to_composes_with_the_other_form_helper_flags() {
    // `{snake}_form_for` grows one trailing parameter per opt-in feature (`lock_version`,
    // `exclude_parent_fk`). Passing them out of order still compiles the generator but emits a
    // child module that does not compile.
    let tmp = project_with_scaffolded_parent();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &[
            "body:Text".into(),
            "post:references".into(),
            "lock_version:i32".into(),
        ],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/comments.rs");
    let decl = routes
        .find("    lock_version: Option<i32>,\n    exclude_parent_fk: bool,")
        .unwrap_or_else(|| {
            panic!("helper params must be declared lock_version-then-exclude:\n{routes}")
        });
    assert!(decl > 0);
    // The nested call passes them in the same order: no version, hide the FK.
    assert!(
        routes.contains("submit_field, &[], None, true)"),
        "the nested form call must match the declaration order:\n{routes}"
    );
    // …and the flat create call: no version, keep the FK select.
    assert!(
        routes.contains("submit_field.as_ref(), &post_id_options, None, false)"),
        "the flat create call must match the declaration order:\n{routes}"
    );
}

#[test]
fn belongs_to_scopes_the_nested_list_like_the_flat_index() {
    // The nested list shows the same rows as the owner-scoped, `#[secured]` flat index, so it
    // needs the same scoping or it leaks other users' children.
    let tmp = project_with_scaffolded_parent();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &[
            "body:Text".into(),
            "post:references".into(),
            "user_id:i64".into(),
        ],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(
        routes.contains(".filter(comments::user_id.eq(owner_id))"),
        "the nested list must be owner-scoped:\n{routes}"
    );
    assert!(
        routes
            .contains("#[secured]\n#[get(\"/posts/{post_id}/comments\", name = \"nested_index\")]"),
        "the nested page must be secured like the flat index:\n{routes}"
    );
    // A scaffold with NO owner column keeps the unscoped list and no
    // `#[secured]` — matching its own flat index.
    let plan = nested_comment_plan(&project_with_scaffolded_parent());
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(!routes.contains("owner_id"), "{routes}");
    assert!(
        routes.contains("\n#[get(\"/posts/{post_id}/comments\", name = \"nested_index\")]"),
        "{routes}"
    );
}

#[test]
fn belongs_to_refuses_a_sharded_parent() {
    // The child's flags cannot see that its parent is sharded. A sharded parent holds a
    // `ShardedDb`, which will not coerce to the `&mut Db` the injected `children_section` call
    // borrows.
    let tmp = project_with_main(default_main());
    let parent = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                sharded: true,
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    parent.execute(Flags::default()).unwrap();

    let err = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("ShardedDb"), "got: {msg}");
}

#[test]
fn belongs_to_nested_list_headers_are_not_advertised_as_sortable() {
    // The nested list runs a fixed `ORDER BY id DESC` and extracts no
    // `ListQuery`, so a sortable header would render a link that reloads the
    // identical list and an `aria-sort` that never changes.
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    let section = routes
        .split("async fn children_section_with(")
        .nth(1)
        .expect("children_section_with helper");
    let section = section.split("async fn nested_view(").next().unwrap();
    assert!(
        !section.contains(".sortable("),
        "the nested columns must not advertise sorting the handler cannot do:\n{section}"
    );
    // The flat index still sorts.
    assert!(routes.contains(".sortable(\"body\")"), "{routes}");
}

#[test]
fn belongs_to_nested_routes_404_on_a_parent_that_does_not_exist() {
    // A path id is untrusted. Without a probe, `GET /posts/999/comments`
    // renders a plausible-looking empty list + form, and submitting that
    // form surfaces the foreign-key violation as a 500 instead of a 404.
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(
        routes.contains("async fn require_post(db: &mut Db, post_id: i64)"),
        "missing the parent-existence probe:\n{routes}"
    );
    assert!(
        routes.contains(".map_err(AutumnError::not_found)?"),
        "the probe must 404, not 500:\n{routes}"
    );
    // Both untrusted-path entry points run it: the page wrapper (which
    // backs `nested_index` AND the 422 re-render) and the create's insert.
    let view = routes
        .split("async fn nested_view(")
        .nth(1)
        .expect("nested_view helper");
    assert!(view.contains("require_post(db, post_id).await?;"), "{view}");
    let create = routes
        .split("pub async fn nested_create(")
        .nth(1)
        .expect("nested_create handler");
    let probe = create
        .find("require_post(&mut db, *post_id).await?;")
        .expect("nested_create must probe the parent");
    let insert = create
        .find("diesel::insert_into(comments::table)")
        .expect("nested_create must insert");
    assert!(
        probe < insert,
        "the probe must run BEFORE the insert:\n{create}"
    );
}

#[test]
fn destroy_unmounts_nested_routes_even_without_the_belongs_to_flag() {
    // `--belongs-to` is typed once. Omitting it on `destroy` must not leave `main.rs` mounting
    // handlers from the deleted module.
    temp_env::with_vars(
        [
            ("AUTUMN_DATABASE__PRIMARY_URL", None::<&str>),
            ("AUTUMN_DATABASE__URL", None::<&str>),
            ("DATABASE_URL", None::<&str>),
        ],
        || {
            let tmp = project_with_scaffolded_parent();
            nested_comment_plan(&tmp).execute(Flags::default()).unwrap();
            let main_path = tmp.path().join("src/main.rs");
            assert!(
                fs::read_to_string(&main_path)
                    .unwrap()
                    .contains("routes::comments::nested_index")
            );

            // Recompute the plan WITHOUT `--belongs-to`, exactly as a
            // forgetful `autumn destroy scaffold Comment …` would.
            let revert = plan_scaffold_with_options_for_revert(
                tmp.path(),
                "Comment",
                &["body:Text".into(), "post:references".into()],
                "20260428000000",
                &ScaffoldOptions::default(),
            )
            .unwrap();
            revert
                .revert(Flags {
                    force: true,
                    ..Flags::default()
                })
                .unwrap();

            let main = fs::read_to_string(&main_path).unwrap();
            assert!(!main.contains("nested_index"), "{main}");
            assert!(!main.contains("nested_create"), "{main}");
            let parent = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
            assert!(!parent.contains("children_section"), "{parent}");
            assert!(!parent.contains("autumn:nested"), "{parent}");
        },
    );
}

#[test]
fn regenerating_without_the_flag_keeps_an_existing_nesting_intact() {
    // A later `generate … --force` rarely repeats `--belongs-to`, and the child module, the
    // `main.rs` mounts and the parent's `children_section` call must still agree.
    let tmp = project_with_scaffolded_parent();
    nested_comment_plan(&tmp).execute(Flags::default()).unwrap();

    let regen = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &ScaffoldOptions::default(),
    )
    .unwrap();

    let routes = action_contents(&regen, "src/routes/comments.rs");
    assert!(
        routes.contains("pub async fn nested_index("),
        "the regenerated module must keep its nested handlers:\n{routes}"
    );
    let main = action_contents(&regen, "src/main.rs");
    assert!(main.contains("routes::comments::nested_index"), "{main}");
    assert!(main.contains("routes::comments::nested_create"), "{main}");
    // The inference is surfaced, never silent.
    assert!(
        regen
            .warnings
            .iter()
            .any(|w| w.contains("still nests comments") && w.contains("--belongs-to Post")),
        "expected a warning naming the recovered parent; got: {:?}",
        regen.warnings
    );
}

#[test]
fn regenerating_after_dropping_the_foreign_key_is_refused_before_anything_is_written() {
    // With the FK gone, the parent's `children_section` call would point at a helper the
    // regenerated module no longer defines. A warning would report success on an app that does
    // not compile, so refuse before writing anything.
    let tmp = project_with_scaffolded_parent();
    nested_comment_plan(&tmp).execute(Flags::default()).unwrap();
    let parent_before = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    let err = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into()],
        "20260428000000",
        &ScaffoldOptions::default(),
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("already nested under posts"), "got: {msg}");
    assert!(msg.contains("Nothing has been written"), "got: {msg}");
    assert!(msg.contains("no longer compile"), "got: {msg}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap(),
        parent_before,
        "a refusal must not touch the parent"
    );
}

#[test]
fn re_parenting_an_already_nested_resource_is_refused() {
    // This one compiles: `posts.rs` keeps calling `children_section(&mut db, row.id, …)`, but
    // the regenerated helper filters on `user_id`, so Post #3's page would list User #3's
    // comments and its inline form would create rows owned by that user.
    let tmp = project_with_scaffolded_parent();
    // A second scaffolded parent to re-point at.
    plan_scaffold(
        tmp.path(),
        "User",
        &["name:String".into()],
        "20260427000001",
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &[
            "body:Text".into(),
            "post:references".into(),
            "user:references".into(),
        ],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let err = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &[
            "body:Text".into(),
            "post:references".into(),
            "user:references".into(),
        ],
        "20260428000000",
        &ScaffoldOptions {
            belongs_to: Some("User".to_owned()),
            ..ScaffoldOptions::default()
        },
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("already nested under posts"), "got: {msg}");
    assert!(
        msg.contains("binds comments to users instead"),
        "got: {msg}"
    );
    assert!(
        msg.contains("quietly serves the wrong rows"),
        "the message must name the failure mode — this shape COMPILES:\n{msg}"
    );
}

#[test]
fn regenerating_the_parent_keeps_the_children_section_it_carries() {
    // `Post`'s plan has no `Nesting`, so its re-rendered template knows nothing about comments.
    // Without the re-apply, `--force` on the parent drops the children list and markers, and a
    // later child regeneration finds no markers and emits no nested handlers while `main.rs`
    // still mounts them.
    let tmp = project_with_scaffolded_parent();
    nested_comment_plan(&tmp).execute(Flags::default()).unwrap();

    let regen = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    let parent = action_contents(&regen, "src/routes/posts.rs");
    assert!(
        parent.contains("// autumn:nested:comments"),
        "the markers are the only durable record of the relationship:\n{parent}"
    );
    assert!(
        parent.contains("crate::routes::comments::children_section("),
        "{parent}"
    );
    assert!(parent.contains("(__autumn_children_comments)"), "{parent}");
}

#[test]
fn destroying_a_parent_that_still_has_nested_children_is_refused() {
    // Deleting posts.rs and schema::posts breaks comments.rs, which imports both, while the
    // nested routes stay mounted. The divergence check stops the default destroy only by
    // accident and `--force` skips it, so refuse explicitly.
    let tmp = project_with_scaffolded_parent();
    nested_comment_plan(&tmp).execute(Flags::default()).unwrap();

    let err = plan_scaffold_with_options_for_revert(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions::default(),
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("comments is nested under posts"), "got: {msg}");
    assert!(msg.contains("Destroy comments first"), "got: {msg}");
    assert!(msg.contains("crate::routes::posts::paths"), "got: {msg}");

    // …and the child's own destroy is unaffected: it is the operation the
    // refusal points at, so it must not refuse itself.
    plan_scaffold_with_options_for_revert(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &ScaffoldOptions::default(),
    )
    .expect("destroying the CHILD must still be allowed");
}

#[test]
fn regenerating_a_nested_parent_into_an_incompatible_variant_is_refused() {
    // A marker landing is not enough: a `--sharded` parent's `show` takes the injection, then
    // fails to compile because `children_section` borrows `&mut Db`. The parent's regeneration
    // runs none of the child's `resolve` preflights, so it checks them here.
    let tmp = project_with_scaffolded_parent();
    nested_comment_plan(&tmp).execute(Flags::default()).unwrap();
    let before = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    let err = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ScaffoldOptions {
            model: ModelOptions {
                sharded: true,
                ..ModelOptions::default()
            },
            ..ScaffoldOptions::default()
        },
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("comments is nested under posts"), "got: {msg}");
    assert!(msg.contains("Nothing has been written"), "got: {msg}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap(),
        before,
        "a refusal must not touch the parent"
    );
}

#[test]
fn the_injected_show_carries_the_lint_allowance_its_extra_extractors_need() {
    // Generated projects run `cargo clippy --all-targets -- -D warnings`. `show` already takes
    // three parameters, so six more trip `too_many_arguments`, which `cargo check` does not
    // report. The allowance carries the extractors marker and comes off with them.
    let tmp = project_with_scaffolded_parent();
    let plan = nested_comment_plan(&tmp);
    let parent = action_contents(&plan, "src/routes/posts.rs");
    let allow = parent
        .find("#[allow(clippy::too_many_arguments)] // autumn:nested-extractors")
        .expect("the injected show needs a lint allowance");
    let sig = parent.find("pub async fn show(").expect("show");
    assert!(
        allow < sig,
        "the allowance must precede the signature:\n{parent}"
    );

    let reverted = super::super::nested::remove_nested_child_section(&parent, "comments");
    assert!(
        !reverted.contains("#[allow(clippy::too_many_arguments)] // autumn:nested"),
        "the allowance must come off with the extractors:\n{reverted}"
    );
}

#[test]
fn without_belongs_to_the_scaffold_output_is_unchanged() {
    let tmp = project_with_scaffolded_parent();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260428000000",
        &ScaffoldOptions::default(),
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/comments.rs");
    assert!(!routes.contains("nested_index"), "{routes}");
    assert!(!routes.contains("children_section"), "{routes}");
    assert!(!routes.contains("exclude_parent_fk"), "{routes}");
    // The parent's routes file is not touched at all.
    assert!(
        !plan
            .actions
            .iter()
            .any(|a| a.path().ends_with("routes/posts.rs")),
        "a flat scaffold must never patch a sibling resource"
    );
}

// ── Trash view + restore/purge (issue #1332) ───────────────────────────

/// A `--soft-delete` `Post` scaffold's options, with `extra` applied on top.
fn trash_options(extra: impl FnOnce(&mut ScaffoldOptions)) -> ScaffoldOptions {
    let mut options = ScaffoldOptions {
        model: ModelOptions {
            soft_delete: true,
            ..Default::default()
        },
        ..Default::default()
    };
    extra(&mut options);
    options
}

/// Plan a `Post` scaffold with `options` and return the whole plan, so a
/// test can read the routes module, `main.rs`, and the smoke test together.
fn trash_plan(options: &ScaffoldOptions, extra_fields: &[&str]) -> Plan {
    let tmp = project_with_main(default_main());
    let mut fields = bulk_fields();
    fields.extend(extra_fields.iter().map(|f| (*f).to_owned()));
    let plan =
        plan_scaffold_with_options(tmp.path(), "Post", &fields, "20260427000000", options).unwrap();
    // Planning reads every file up front; the assertions read the in-memory action contents.
    drop(tmp);
    plan
}

/// The routes module a `--soft-delete` `Post` scaffold emits.
fn trash_routes(options: &ScaffoldOptions) -> String {
    action_contents(&trash_plan(options, &[]), "src/routes/posts.rs")
}

/// The default (standard, non-owner) `--soft-delete` routes module.
fn trash_routes_default() -> String {
    trash_routes(&trash_options(|_| {}))
}

/// Every word the trash surface introduces. Deliberately whole WORDS
/// (`trash`, `restore`, `purge`, `only_deleted`) rather than the precise
/// call sites: a gated-off variant must carry no trace of the feature at
/// all, and matching on the narrow spellings would miss a stray link,
/// comment, or doc line that leaked through a gate.
const TRASH_WORDS: &[&str] = &[
    "trash",
    "Trash",
    "restore",
    "Restore",
    "purge",
    "Purge",
    "only_deleted",
];

fn assert_no_trash_surface(routes: &str, main: &str, label: &str) {
    for word in TRASH_WORDS {
        assert!(
            !routes.contains(word),
            "{label} must not emit `{word}` anywhere:\n{routes}"
        );
    }
    for entry in ["::trash", "::restore", "::purge"] {
        assert!(
            !main.contains(entry),
            "{label} must not mount `{entry}`:\n{main}"
        );
    }
}

#[test]
fn soft_delete_emits_trash_route_listing_via_the_only_deleted_scope() {
    let routes = trash_routes_default();
    assert!(
        routes.contains("#[get(\"/posts/trash\")]"),
        "a --soft-delete scaffold must emit GET /posts/trash:\n{routes}"
    );
    let trash = handler_slice(&routes, "trash");
    assert!(
        trash.contains("repo.page_only_deleted(&page_req)"),
        "the trash list must come from the generated only_deleted scope:\n{trash}"
    );
    assert!(
        !trash.contains("deleted_at.is_not_null()"),
        "the trash list must not hand-roll a deleted_at filter:\n{trash}"
    );
}

#[test]
fn soft_delete_index_links_to_the_trash_view() {
    let routes = trash_routes_default();
    let index = handler_slice(&routes, "index");
    assert!(
        index.contains("paths::trash()") && index.contains("\"Trash\""),
        "the index must link to the trash view:\n{index}"
    );
}

#[test]
fn trash_rows_render_csrf_protected_restore_and_purge_controls() {
    let routes = trash_routes_default();
    let trash = handler_slice(&routes, "trash");
    assert!(
        trash.contains("paths::restore(row.id)"),
        "each trash row needs a Restore control:\n{trash}"
    );
    assert!(
        trash.contains("paths::purge(row.id)"),
        "each trash row needs a Purge control:\n{trash}"
    );
    assert!(
        trash.contains("csrf_input(csrf.as_ref(), csrf_field.as_ref())"),
        "the Restore control must carry the CSRF hidden input:\n{trash}"
    );
    assert!(
        trash.contains("csrf: Option<CsrfToken>"),
        "the trash handler must extract a CSRF token for its row forms:\n{trash}"
    );
    // Submit controls go through the typed `a11y` button, whose constructor requires an
    // accessible name (#1706).
    assert!(
        trash.contains("autumn_web::a11y::Button::new(\"Restore\").submit()"),
        "Restore must render through the a11y Button primitive:\n{trash}"
    );
    // One confirm dialog per row, so each title names its row; identical titles would stack
    // indistinguishable headings and never say which row is destroyed.
    assert!(
        trash.contains("format!(\"Permanently delete post {}?\", row.id)"),
        "the purge dialog must name the row it destroys:\n{trash}"
    );
    // Purge confirms through the framework's server-rendered dialog. An
    // inline `onclick` would be blocked by the default `script-src 'self'`
    // CSP, so the form would submit with no prompt at all.
    assert!(
        trash.contains("autumn_web::widgets::confirm_action(")
            && trash.contains("ConfirmActionConfig::new()"),
        "Purge must require an explicit, CSP-safe confirm step:\n{trash}"
    );
    assert!(
        trash.contains("purge_csrf"),
        "the Purge control must carry a CSRF token:\n{trash}"
    );
    assert!(
        !trash.contains("onclick="),
        "an inline onclick confirm is blocked by the default CSP:\n{trash}"
    );
}

#[test]
fn restore_handler_is_secured_calls_the_repository_and_returns_to_trash() {
    let routes = trash_routes_default();
    assert!(
        routes.contains("#[secured]\n#[post(\"/posts/{id}/restore\")]"),
        "restore must be a secured POST route:\n{routes}"
    );
    let restore = handler_slice(&routes, "restore");
    assert!(
        restore.contains("repo.restore(row.id).await?"),
        "restore must call the generated repository restore:\n{restore}"
    );
    assert!(
        restore.contains("posts::deleted_at.is_not_null()"),
        "restore must only reach rows that are actually in the trash:\n{restore}"
    );
    assert!(
        restore.contains("flash.success("),
        "restore must surface a flash confirmation:\n{restore}"
    );
    assert!(
        restore.contains("Redirect::to(&paths::trash())"),
        "restore must redirect back to the trash view:\n{restore}"
    );
}

#[test]
fn purge_handler_is_secured_calls_the_repository_and_returns_to_trash() {
    let routes = trash_routes_default();
    assert!(
        routes.contains("#[secured]\n#[post(\"/posts/{id}/purge\")]"),
        "purge must be a secured POST route:\n{routes}"
    );
    let purge = handler_slice(&routes, "purge");
    assert!(
        purge.contains("repo.purge(row.id).await?"),
        "purge must call the generated repository purge:\n{purge}"
    );
    assert!(
        purge.contains("posts::deleted_at.is_not_null()"),
        "purge must never hard-delete a live row:\n{purge}"
    );
    assert!(
        !purge.contains("diesel::delete("),
        "purge must route the hard delete through the repository:\n{purge}"
    );
    assert!(
        purge.contains("flash.success("),
        "purge must surface a flash confirmation:\n{purge}"
    );
    assert!(
        purge.contains("Redirect::to(&paths::trash())"),
        "purge must redirect back to the trash view:\n{purge}"
    );
}

#[test]
fn restore_and_purge_record_authorize_the_row_they_load() {
    let routes = trash_routes_default();
    for name in ["restore", "purge"] {
        let handler = handler_slice(&routes, name);
        assert!(
            handler.contains(
                "autumn_web::authorization::authorize::<Post>(&state, &session, \"delete\", &row)"
            ),
            "{name} must record-authorize its target row:\n{handler}"
        );
    }
}

#[test]
fn trash_surface_is_exported_through_the_typed_paths_module() {
    let routes = trash_routes_default();
    for name in ["    trash,", "    restore,", "    purge,"] {
        assert!(
            routes.contains(name),
            "the paths! block must export `{name}`:\n{routes}"
        );
    }
}

#[test]
fn trash_surface_is_mounted_in_main_rs() {
    let plan = trash_plan(&trash_options(|_| {}), &[]);
    let main = action_contents(&plan, "src/main.rs");
    for entry in [
        "routes::posts::trash",
        "routes::posts::restore",
        "routes::posts::purge",
    ] {
        assert!(
            main.contains(entry),
            "main.rs must mount `{entry}`:\n{main}"
        );
    }
}

#[test]
fn soft_delete_smoke_test_exercises_the_full_trash_lifecycle() {
    let plan = trash_plan(&trash_options(|_| {}), &[]);
    let test_src = action_contents(&plan, "tests/post.rs");
    assert!(
        test_src.contains("async fn posts_trash_restore_purge_lifecycle()"),
        "a --soft-delete scaffold must generate the trash lifecycle test:\n{test_src}"
    );
    for step in [
        "/posts/1/delete",
        "/posts/trash",
        "/posts/1/restore",
        "/posts/1/purge",
    ] {
        assert!(
            test_src.contains(step),
            "the lifecycle test must exercise `{step}`:\n{test_src}"
        );
    }
}

#[test]
fn scaffold_without_soft_delete_emits_no_trash_surface() {
    let plan = trash_plan(&ScaffoldOptions::default(), &[]);
    assert_no_trash_surface(
        &action_contents(&plan, "src/routes/posts.rs"),
        &action_contents(&plan, "src/main.rs"),
        "a scaffold without --soft-delete",
    );
    let test_src = action_contents(&plan, "tests/post.rs");
    assert!(
        !test_src.contains("trash"),
        "a scaffold without --soft-delete must generate no trash test:\n{test_src}"
    );
}

#[test]
fn gated_off_soft_delete_variants_emit_no_trash_surface() {
    // `--live` / `--live-validation`: a restore bypasses the repository's
    // broadcasting `save`, so the SSE list would never learn about the row.
    // `--sharded`: `page_only_deleted` refuses to fan out, so a trash page
    // would silently show one shard's deletions.
    let cases: [(&str, ScaffoldOptions, &[&str]); 4] = [
        ("--live", trash_options(|o| o.live = true), &[]),
        (
            "--live-validation",
            trash_options(|o| o.live_validation = true),
            &[],
        ),
        ("--sharded", trash_options(|o| o.model.sharded = true), &[]),
        // There is no owner-filtered deleted-rows scope, and re-deriving the owner filter in a
        // second handler is how a list endpoint leaks other users' rows.
        ("owner-scoped", trash_options(|_| {}), &["user:references"]),
    ];
    for (label, options, extra_fields) in cases {
        let plan = trash_plan(&options, extra_fields);
        assert_no_trash_surface(
            &action_contents(&plan, "src/routes/posts.rs"),
            &action_contents(&plan, "src/main.rs"),
            label,
        );
    }
}

/// The trash gate is computed TWICE — once in `plan_scaffold_with_options_impl`
/// (which decides what `main.rs` mounts and whether the lifecycle test is
/// appended) and once in `render_routes_file` (which decides what the routes
/// module emits). If they ever disagree, the generated app either mounts a
/// handler that does not exist — it will not compile — or emits dead code
/// nothing routes to. Rather than trusting the two comments that say "must
/// agree", check the actual outputs against each other across the whole flag
/// matrix.
#[test]
fn the_mounted_trash_routes_always_match_the_emitted_ones() {
    /// One scaffold flag, applied to the options under test.
    type Toggle = fn(&mut ScaffoldOptions);
    let toggles: [(&str, Toggle); 7] = [
        ("api", |o| o.api = true),
        ("live", |o| o.live = true),
        ("live_validation", |o| o.live_validation = true),
        ("sharded", |o| o.model.sharded = true),
        ("no_policy", |o| o.no_policy = true),
        ("searchable", |o| {
            o.model.searchable = vec!["title".to_owned()];
        }),
        ("soft_delete", |o| o.model.soft_delete = true),
    ];
    // The counters catch the loop degenerating into a no-op if the planner starts refusing most
    // of the matrix.
    let mut planned = 0usize;
    let mut with_trash = 0usize;
    // Every subset of the toggles, crossed with "does the model carry an
    // owner column" (which is what makes the index owner-scoped).
    for mask in 0u32..(1 << toggles.len()) {
        for owner in [false, true] {
            let mut options = ScaffoldOptions::default();
            let mut label: Vec<&str> = Vec::new();
            for (bit, (name, apply)) in toggles.iter().enumerate() {
                if mask & (1 << bit) != 0 {
                    apply(&mut options);
                    label.push(name);
                }
            }
            if owner {
                label.push("owner");
            }
            // The planner refuses some combinations (`--searchable` with an owner-scoped
            // `--sharded` or `--live`, #1841); skip them.
            let extra_fields: &[&str] = if owner { &["user:references"] } else { &[] };
            let tmp = project_with_main(default_main());
            let mut fields = bulk_fields();
            fields.extend(extra_fields.iter().map(|f| (*f).to_owned()));
            let Ok(plan) =
                plan_scaffold_with_options(tmp.path(), "Post", &fields, "20260427000000", &options)
            else {
                continue;
            };
            planned += 1;
            let routes = action_contents(&plan, "src/routes/posts.rs");
            let main = action_contents(&plan, "src/main.rs");
            let label = label.join("+");
            if routes.contains("pub async fn trash(") {
                with_trash += 1;
            }
            for name in ["trash", "restore", "purge"] {
                let emitted = routes.contains(&format!("pub async fn {name}("));
                let mounted = main.contains(&format!("routes::posts::{name}"));
                assert_eq!(
                    emitted, mounted,
                    "[{label}] `{name}` is emitted={emitted} but mounted={mounted} — \
                         the two gates disagree, so the generated app would not compile"
                );
            }
            // The generated lifecycle test sits behind the same gate, so it must appear exactly
            // when the handlers do.
            let test_src = action_contents(&plan, "tests/post.rs");
            assert_eq!(
                routes.contains("pub async fn trash("),
                test_src.contains("trash_restore_purge_lifecycle"),
                "[{label}] the generated lifecycle test must track the trash handlers"
            );
        }
    }
    assert!(
        planned > 200,
        "the flag matrix should plan most of its {} combinations, planned {planned}",
        2 << toggles.len()
    );
    assert!(
        with_trash > 0,
        "the matrix must include combinations that DO emit the trash surface, \
             otherwise it only proves the feature is always off"
    );
}

#[test]
fn regenerating_without_soft_delete_unmounts_the_trash_routes() {
    let tmp = project_with_main(default_main());
    // First run: the trash surface is mounted.
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &bulk_fields(),
        "20260427000000",
        &trash_options(|_| {}),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(main.contains("routes::posts::trash"), "{main}");

    // Second run without the flag, as after a forgotten re-scaffold. `update_main_rs` only
    // adds, so without the prune the trash entries would point at handlers that no longer exist
    // and the project would not compile.
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &bulk_fields(),
        "20260427000000",
        &ScaffoldOptions::default(),
    )
    .unwrap()
    .execute(Flags {
        force: true,
        ..Default::default()
    })
    .unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    for entry in [
        "routes::posts::trash",
        "routes::posts::restore",
        "routes::posts::purge",
    ] {
        assert!(
            !main.contains(entry),
            "regenerating without --soft-delete must unmount `{entry}`:\n{main}"
        );
    }
    // The routes that ARE still emitted stay mounted.
    assert!(main.contains("routes::posts::destroy"), "{main}");
}

#[test]
fn destroying_without_soft_delete_unmounts_the_trash_routes() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &bulk_fields(),
        "20260427000000",
        &trash_options(|_| {}),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    // `autumn destroy scaffold Post` without repeating `--soft-delete`. A trash entry left in
    // `main.rs` would point at the deleted routes module.
    plan_scaffold_with_options_for_revert(
        tmp.path(),
        "Post",
        &bulk_fields(),
        "20260427000000",
        &ScaffoldOptions::default(),
    )
    .unwrap()
    .revert(Flags {
        force: true,
        ..Flags::default()
    })
    .unwrap();

    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    for entry in [
        "routes::posts::trash",
        "routes::posts::restore",
        "routes::posts::purge",
        // The rest of the resource's entries come off the same way.
        "routes::posts::index",
        "routes::posts::destroy",
    ] {
        assert!(
            !main.contains(entry),
            "destroy without --soft-delete must unmount `{entry}`:\n{main}"
        );
    }
}

#[test]
fn soft_delete_slug_scaffold_reserves_the_trash_segment() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
        &trash_options(|_| {}),
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    // `GET /posts/trash` is a static sibling the router prefers over `GET /posts/{slug}`, so a
    // slug of `trash` would be unreachable. The collision probe reserves it like `new` and
    // `search`.
    assert!(
        routes.contains("candidate != \"trash\""),
        "a soft-delete slug scaffold must reserve the `trash` segment:\n{routes}"
    );
}

#[test]
fn scaffold_without_trash_view_does_not_reserve_the_trash_segment() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "slug:slug{from:title}".into()],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(
        !routes.contains("candidate != \"trash\""),
        "a scaffold with no trash route must not reserve the segment:\n{routes}"
    );
}

#[test]
fn soft_delete_destroy_flash_says_where_the_row_went() {
    // With a Trash page in the app, "deleted" is no longer what happened.
    assert!(
        trash_routes_default().contains(r#"flash.success("Post moved to Trash")"#),
        "a soft-delete scaffold with a trash view must say the row moved there"
    );
    // Without one there is nowhere to point the user, so the wording stays.
    let plain = trash_routes(&trash_options(|o| o.model.sharded = true));
    assert!(
        plain.contains(r#"flash.success("Post deleted")"#),
        "a scaffold with no trash view keeps the original delete wording"
    );
}

#[test]
fn soft_delete_without_a_trash_view_warns_and_says_why() {
    // Every gated-off variant explains itself at generation time rather than
    // leaving the author to notice the missing Trash link.
    let cases: [(&str, ScaffoldOptions, &[&str]); 4] = [
        ("--api", trash_options(|o| o.api = true), &[]),
        ("--live", trash_options(|o| o.live = true), &[]),
        ("--sharded", trash_options(|o| o.model.sharded = true), &[]),
        ("owner-scoped", trash_options(|_| {}), &["user:references"]),
    ];
    for (label, options, extra_fields) in cases {
        let plan = trash_plan(&options, extra_fields);
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("no Trash view generated for posts")),
            "{label} must warn that --soft-delete generated no trash view: {:?}",
            plan.warnings
        );
    }
    // A scaffold that DOES get the trash view says nothing about it.
    let plan = trash_plan(&trash_options(|_| {}), &[]);
    assert!(
        !plan.warnings.iter().any(|w| w.contains("Trash")),
        "a scaffold that gets the trash view must not warn: {:?}",
        plan.warnings
    );
}

#[test]
fn api_soft_delete_scaffold_emits_no_trash_surface() {
    let plan = trash_plan(&trash_options(|o| o.api = true), &[]);
    // `--api` emits no HTML routes module, so `main.rs` must mount nothing from one.
    let main = action_contents(&plan, "src/main.rs");
    for entry in ["::trash", "::restore", "::purge"] {
        assert!(
            !main.contains(entry),
            "an --api scaffold must not mount `{entry}`:\n{main}"
        );
    }
}

// ── `{encrypted}` at-rest column encryption (issue #1340) ───────────────

/// AC3/AC5 end-to-end: a scaffolded `{encrypted}` column lands as
/// `#[encrypted]` on the model, `TEXT` in the migration, and a plain
/// `String` on the struct — with the non-encrypted sibling untouched.
#[test]
fn scaffold_encrypted_field_emits_attribute_and_text_column() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &[
            "username:String".into(),
            "api_token:String{encrypted}".into(),
            "email:String{encrypted:deterministic}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/account.rs")).unwrap();
    assert!(
        model.contains("#[encrypted]\n    pub api_token: String,"),
        "model: {model}"
    );
    assert!(
        model.contains("#[encrypted(deterministic)]\n    pub email: String,"),
        "model: {model}"
    );
    assert!(model.contains("pub username: String,"), "model: {model}");

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_accounts/up.sql"),
    )
    .unwrap();
    assert!(up.contains("api_token TEXT NOT NULL"), "up.sql: {up}");
    assert!(up.contains("email TEXT NOT NULL"), "up.sql: {up}");
}

/// AC6 (`--query` half): a derived equality lookup on a RANDOMIZED
/// encrypted column compiles but fails at runtime with
/// `EncryptionError::RandomizedEqualityLookup`. Refuse at generate time.
#[test]
fn scaffold_query_on_randomized_encrypted_field_is_rejected() {
    let tmp = project_with_main(default_main());
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Account",
        &["api_token:String{encrypted}".into()],
        "20260427000000",
        &ScaffoldOptions {
            queries: vec!["find_by_api_token:api_token".into()],
            ..ScaffoldOptions::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("api_token"), "must name the field: {msg}");
    assert!(
        msg.contains("deterministic"),
        "must point at the fix: {msg}"
    );
}

/// The deterministic mode is exactly what makes the lookup legal — the
/// repository macro encodes the bound parameter through the encrypted-column
/// registry at runtime, so `find_by_email` matches stored ciphertext.
#[test]
fn scaffold_query_on_deterministic_encrypted_field_is_allowed() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Account",
        &["email:String{encrypted:deterministic}".into()],
        "20260427000000",
        &ScaffoldOptions {
            queries: vec!["find_by_email:email".into()],
            ..ScaffoldOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let repo = fs::read_to_string(tmp.path().join("src/repositories/account.rs")).unwrap();
    assert!(
        repo.contains("fn find_by_email(email: String) -> Vec<Account>;"),
        "repo: {repo}"
    );
}

/// A `:unique` deterministic encrypted column still gets its free
/// `find_by_<col>` and its `CREATE UNIQUE INDEX` (the index enforces real
/// plaintext uniqueness because equal plaintext yields equal ciphertext).
#[test]
fn scaffold_unique_deterministic_encrypted_field_keeps_find_by_and_index() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &["email:String{encrypted:deterministic}:unique".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let repo = fs::read_to_string(tmp.path().join("src/repositories/account.rs")).unwrap();
    assert!(
        repo.contains("fn find_by_email(email: String) -> Vec<Account>;"),
        "repo: {repo}"
    );
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_accounts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("CREATE UNIQUE INDEX idx_accounts_email_unique ON accounts (email);"),
        "up.sql: {up}"
    );
}

/// R11: the index table must not advertise a sortable header for an
/// encrypted column — the server would order by base64 ciphertext, which
/// bears no relation to the plaintext order the header link promises.
#[test]
fn scaffold_encrypted_column_is_not_sortable_in_the_index() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &[
            "username:String".into(),
            "api_token:String{encrypted}".into(),
            "email:String{encrypted:deterministic}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/accounts.rs");
    assert!(
        routes.contains(r#".sortable("username")"#),
        "a plain column stays sortable: {routes}"
    );
    assert!(
        !routes.contains(r#".sortable("api_token")"#),
        "a randomized encrypted column must not render a sort link: {routes}"
    );
    assert!(
        !routes.contains(r#".sortable("email")"#),
        "a deterministic encrypted column must not render a sort link: {routes}"
    );
}

/// R12: the scaffold's next-steps must tell the developer to provision key
/// material, or the first write to the new resource fails at runtime.
#[test]
fn scaffold_with_encrypted_field_warns_about_key_material() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &["api_token:String{encrypted}".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("autumn credentials edit")
                && w.contains("active_record_encryption.primary_key")),
        "warnings: {:?}",
        plan.warnings
    );
}

/// The scaffold's standard (raw-diesel) `update` handler writes a `.set((…))`
/// tuple built from the submitted form. For an encrypted column that tuple
/// must bind the value through the encrypting diesel wrapper — a bare
/// `col.eq(new.col)` would store the **plaintext** in a column the reader
/// then tries to decrypt, which is both a silent data leak and a guaranteed
/// `MalformedEnvelope` on the next read. This is the single most important
/// assertion in the slice: the whole point of `{encrypted}` is that no
/// scaffolded path ever writes plaintext.
#[test]
fn scaffold_update_binds_encrypted_columns_through_the_encrypting_wrapper() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &[
            "username:String".into(),
            "api_token:String{encrypted}".into(),
            "email:String{encrypted:deterministic}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/accounts.rs");

    assert!(
            routes.contains(
                "accounts::api_token.eq(autumn_web::encryption::RandomizedText::from(new.api_token.clone()))"
            ),
            "a randomized column must bind through `RandomizedText`:\n{routes}"
        );
    assert!(
        routes.contains(
            "accounts::email.eq(autumn_web::encryption::DeterministicText::from(new.email.clone()))"
        ),
        "a deterministic column must bind through `DeterministicText`:\n{routes}"
    );
    // The bare, plaintext-writing form must appear nowhere for either column.
    assert!(
        !routes.contains("accounts::api_token.eq(new.api_token.clone())"),
        "the plaintext bind must not survive anywhere:\n{routes}"
    );
    assert!(
        !routes.contains("accounts::email.eq(new.email.clone())"),
        "the plaintext bind must not survive anywhere:\n{routes}"
    );
    // A plaintext column keeps the ordinary bind, byte-for-byte.
    assert!(
        routes.contains("accounts::username.eq(new.username.clone())"),
        "a plaintext column must be unaffected:\n{routes}"
    );
}

/// `#[diesel(serialize_as = …)]` consumes the value, so diesel implements
/// `Insertable` only for the OWNED `New{Model}` — never `&New{Model}`. The
/// scaffold's insert must therefore pass the record by value when the model
/// has an encrypted column, or the generated app does not compile.
#[test]
fn scaffold_insert_passes_owned_record_when_a_column_is_encrypted() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &["api_token:String{encrypted}".into()],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/accounts.rs");
    assert!(
        routes.contains(".values(new)"),
        "an encrypted scaffold must insert the owned record:\n{routes}"
    );
    assert!(
        !routes.contains(".values(&new)"),
        "`&New` is not `Insertable` once a column uses `serialize_as`:\n{routes}"
    );
}

/// …and a scaffold with no encrypted column keeps the borrowed insert it has
/// always emitted, byte-for-byte.
#[test]
fn unencrypted_scaffold_keeps_the_borrowed_insert() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/posts.rs");
    assert!(routes.contains(".values(&new)"), "routes:\n{routes}");
}

/// The nested (`--belongs-to`) create handler writes through the same raw
/// diesel insert, so it needs the same owned record.
#[test]
fn nested_scaffold_insert_passes_owned_record_when_a_column_is_encrypted() {
    let tmp = project_with_scaffolded_parent();
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Token",
        &["post:references".into(), "secret:String{encrypted}".into()],
        "20260428000000",
        &belongs_to_options(),
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/tokens.rs");
    assert!(
        !routes.contains(".values(&new)"),
        "the nested create must not borrow an encrypted record:\n{routes}"
    );
    assert!(routes.contains(".values(new)"), "routes:\n{routes}");
}

/// Review finding: the scaffolded `GET /{plural}/export.csv` streamed the
/// DECRYPTED value of every encrypted column into a file that then leaves
/// the app entirely. `autumn-admin-plugin`'s own `csv_export_columns`
/// already filters `!f.encrypted`; the scaffold now matches it.
#[test]
fn scaffold_csv_export_omits_encrypted_columns() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &[
            "username:String".into(),
            "api_token:String{encrypted}".into(),
            "email:String{encrypted:deterministic}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/accounts.rs");

    assert!(
        routes.contains(r#"&["id", "username", "created_at"]"#),
        "the CSV header row must omit both encrypted columns:\n{routes}"
    );
    for leaked in ["self.api_token", "self.email"] {
        assert!(
            !routes.contains(leaked),
            "an encrypted column must not reach `to_csv_record`: `{leaked}`\n{routes}"
        );
    }
    // The plaintext column still exports, still through the formula guard.
    assert!(
        routes.contains("csv_text_cell(self.username.clone())"),
        "routes:\n{routes}"
    );
}

/// …and a scaffold whose ONLY text column is encrypted must not emit the
/// now-unused `csv_text_cell` helper: an unused `fn` is a `dead_code`
/// warning, and the scaffold's contract is warning-free generated code.
#[test]
fn scaffold_csv_export_drops_the_formula_guard_when_only_encrypted_text_remains() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &["views:i64".into(), "api_token:String{encrypted}".into()],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/accounts.rs");
    assert!(
        !routes.contains("fn csv_text_cell"),
        "no exported column is text-backed, so the guard must not be emitted:\n{routes}"
    );
}

/// Review finding: the index table rendered every row's decrypted secret.
/// A list is a bulk-disclosure surface, so the cell is redacted; the
/// single-record `show` view still renders the real value.
#[test]
fn scaffold_index_redacts_encrypted_cells_but_show_does_not() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Account",
        &[
            "username:String".into(),
            "api_token:String{encrypted}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    let routes = action_contents(&plan, "src/routes/accounts.rs");

    // Index column: redacted, and the closure binds `_row` so the generated
    // app stays warning-free.
    assert!(
        routes.contains(
            "Column::new(\"Api Token\", |_row: &Account| maud::html! { (\"••••••••\") })"
        ),
        "the index cell must be redacted:\n{routes}"
    );
    // Show view: the real value, because the reader routed to one record.
    assert!(
        routes.contains("(\"Api token\", maud::html! { (&row.api_token) })"),
        "the show view must still render the value:\n{routes}"
    );
    // The plaintext sibling is untouched in both.
    assert!(
        routes
            .contains("Column::new(\"Username\", |row: &Account| maud::html! { (&row.username) })"),
        "routes:\n{routes}"
    );
}
// ── Issue #1349: `--i18n` translatable scaffold views ────────────────

/// Every `t!(locale, "key")` key referenced by `src`, in source order.
fn t_macro_keys(src: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = src;
    while let Some(pos) = rest.find("t!(locale, \"") {
        let after = &rest[pos + "t!(locale, \"".len()..];
        let Some(end) = after.find('"') else { break };
        keys.push(after[..end].to_owned());
        rest = &after[end..];
    }
    keys
}

/// Every top-level key defined in an `.ftl` source.
fn ftl_keys(src: &str) -> BTreeSet<String> {
    src.lines()
        .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
        .filter(|l| !l.starts_with(' ') && !l.starts_with('\t'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, _)| k.trim().to_owned())
        .collect()
}

fn i18n_options() -> ScaffoldOptions {
    ScaffoldOptions {
        i18n: true,
        ..Default::default()
    }
}

/// A five-field resource — the shape the issue's success metric measures.
fn i18n_fields() -> Vec<String> {
    vec![
        "title:String".into(),
        "body:Text".into(),
        "published:bool".into(),
        "views:i64".into(),
        "author_name:String".into(),
    ]
}

/// The `html! { … }` view bodies of a generated routes file — every span
/// between a `html! {` and the handler's closing `}))`. Used to assert that
/// no user-facing English literal survives in the markup itself (AC7).
fn view_bodies(routes: &str) -> String {
    let mut out = String::new();
    let mut rest = routes;
    while let Some(pos) = rest.find("html! {") {
        let after = &rest[pos..];
        let end = after.find("\n}").unwrap_or(after.len());
        out.push_str(&after[..end]);
        out.push('\n');
        rest = &after[end..];
    }
    out
}

/// AC6: without `--i18n`, scaffold output is byte-for-byte unchanged.
///
/// What this proves on its own is narrow — both sides run the post-#1349
/// generator, so it pins `ScaffoldOptions::default().i18n == false` and the
/// absence of any i18n artifact, not equality with the pre-#1349 output.
/// The real guard against drift is threefold and lives elsewhere: the
/// several hundred existing tests in this module assert the plain path's
/// exact strings (`Column::new("Id"`, `("Created at", maud::html!`,
/// `confirm('Delete this Post?')`, …) and would fail on any change;
/// `integration::scaffold_i18n::views_look_up_every_user_facing_string_through_the_t_macro`
/// re-generates without the flag and asserts each of those literals is
/// still there; and structurally,
/// [`ViewLabels`](super::super::scaffold_i18n::ViewLabels) returns the
/// caller's own expression verbatim when the flag is off, so there is no
/// second code path that could drift in the first place.
/// A nullable `bool` renders a tri-state select whose three options the
/// DERIVE fills with hardcoded English (`crates/autumn-macros/src/model.rs`'s
/// `form_control_tokens`). Translating the field label and leaving
/// `— Unset —`/`Yes`/`No` beside it is exactly the half-done state this
/// flag exists to remove, so the scaffold overrides the control.
#[test]
fn a_nullable_bool_translates_its_own_options() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "archived:Option<bool>".into()],
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(
        routes.contains(".override_field(\"archived\", autumn_web::form::FieldControl::Select"),
        "the derived control's English options must be replaced:\n{routes}"
    );
    for key in ["common.select.unset", "common.yes", "common.no"] {
        assert!(
            routes.contains(&format!("t!(locale, \"{key}\")")),
            "{key} must be looked up:\n{routes}"
        );
    }
    // The derive's own submitted values are kept, so form parsing is
    // untouched: only the labels beside them change.
    for value in ["(\"\".into()", "(\"true\".into()", "(\"false\".into()"] {
        assert!(routes.contains(value), "{value} missing:\n{routes}");
    }
    // And no English leaks alongside.
    assert!(
        !routes.contains("\"— Unset —\".into()") && !routes.contains("\"Yes\".into()"),
        "{routes}"
    );

    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    assert!(ftl.contains("common.yes = Yes"), "{ftl}");
    assert!(ftl.contains("common.no = No"), "{ftl}");
}

#[test]
fn i18n_omitted_is_byte_identical_to_default() {
    let fields = i18n_fields();

    let tmp_default = project_with_main(default_main());
    plan_scaffold(tmp_default.path(), "Post", &fields, "20260427000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();

    let tmp_explicit = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp_explicit.path(),
        "Post",
        &fields,
        "20260427000000",
        &ScaffoldOptions {
            i18n: false,
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    for rel in [
        "src/routes/posts.rs",
        "src/models/post.rs",
        "src/repositories/post.rs",
        "migrations/20260427000000_create_posts/up.sql",
        "src/main.rs",
        "Cargo.toml",
    ] {
        let a = fs::read_to_string(tmp_default.path().join(rel)).unwrap();
        let b = fs::read_to_string(tmp_explicit.path().join(rel)).unwrap();
        assert_eq!(a, b, "`i18n: false` must not change `{rel}`");
        assert!(
            !b.contains("t!(locale"),
            "non-i18n `{rel}` must carry no `t!` lookups:\n{b}"
        );
    }
    assert!(
        !tmp_default.path().join("i18n/en.ftl").exists(),
        "a non-i18n scaffold must not create an `.ftl` stub"
    );
}

/// AC2: page titles, buttons, links, and per-field labels are `t!` lookups.
#[test]
fn i18n_scaffold_emits_t_macro_lookups_for_every_view_string() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &i18n_fields(),
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    let keys: BTreeSet<String> = t_macro_keys(&routes).into_iter().collect();
    for expected in [
        "common.create",
        "common.save",
        "common.back",
        "common.edit",
        "common.delete",
        "common.show",
        "post.new",
        "post.name.plural",
        "post.field.title",
        "post.field.author_name",
        "post.flash.created",
    ] {
        assert!(
            keys.contains(expected),
            "missing `t!` key `{expected}`; got {keys:?}"
        );
    }
}

/// AC7: no hardcoded English label literal survives in the view body.
#[test]
fn i18n_view_bodies_carry_no_hardcoded_label_literals() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &i18n_fields(),
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let bodies = view_bodies(&routes);

    for literal in [
        "\"New Post\"",
        "\"Create\"",
        "\"Save\"",
        "\"Delete\"",
        "\"Back to list\"",
        "\"Edit\"",
        "\"Show\"",
        "\"Post index\"",
        "\"Posts\"",
        "\"Title\"",
        "\"Author Name\"",
        "\"Author name\"",
    ] {
        assert!(
            !bodies.contains(literal),
            "view body still carries the hardcoded literal {literal}:\n{bodies}"
        );
    }
    // The whole file, not just the markup: labels reach the widgets through
    // `let` bindings and `override_label` calls outside `html! { … }` too.
    assert!(
        !routes.contains("Column::new(\"Title\""),
        "index column headers must be translated:\n{routes}"
    );
    assert!(
        !routes.contains("(\"Created at\", maud::html!"),
        "show property labels must be translated:\n{routes}"
    );
}

/// #2227: the Markdown editor's chrome now reaches the bundle through
/// `RichTextLabels`. The view looks up the toolbar, the hint, and the
/// preview heading like every other label. The flag used to warn here
/// instead.
#[test]
fn i18n_translates_the_rich_text_editor_chrome() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:richtext".into()],
        "20260501000000",
        &i18n_options(),
    )
    .unwrap();
    assert!(
        !plan.warnings.iter().any(|w| w.contains("Markdown editor")),
        "the editor is translated now, so nothing to warn about: {:?}",
        plan.warnings
    );
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains(
            "required_rich_text_area_htmx_with_token_field_with_labels(changeset, \"body\""
        ),
        "the editor must take the labels variant:\n{routes}"
    );
    assert!(
        routes.contains(".preview_heading(&l_rt_preview)")
            && routes.contains(".toolbar_group(&l_rt_toolbar)")
            && routes.contains(".controls(&l_rt_controls)")
            && routes.contains(".hint(&l_rt_hint)"),
        "every chrome label must be passed in:\n{routes}"
    );
    for key in [
        "common.richtext.toolbar",
        "common.richtext.hint",
        "common.richtext.preview",
        "common.richtext.bold",
        "common.richtext.quote",
    ] {
        assert!(
            routes.contains(&format!("t!(locale, \"{key}\")")),
            "{key} must be looked up:\n{routes}"
        );
    }
    // The Markdown syntax is what the user types, so it stays as it is.
    assert!(
        routes.contains("\"**bold**\"") && routes.contains("\"> quote\""),
        "the syntax hints must stay literal:\n{routes}"
    );

    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    assert!(
        ftl.contains("common.richtext.toolbar = Markdown formatting"),
        "{ftl}"
    );
    assert!(ftl.contains("common.richtext.preview = Preview"), "{ftl}");
    assert!(ftl.contains("common.richtext.bold = Bold"), "{ftl}");
    assert!(
        ftl.contains(
            "common.richtext.hint = Markdown supported. HTML is not allowed and is shown \
                 as plain text."
        ),
        "{ftl}"
    );
}

/// #2227: `TransitionLabels` carries the group label and one button label
/// per DISTINCT target state, so two edges into one state share a key and a
/// third state gets its own.
#[test]
fn i18n_translates_the_transition_controls_chrome() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Order",
        &[
            "title:String".into(),
            "status:String:states(draft -> published, published -> archived, \
                 draft -> archived)"
                .into(),
        ],
        "20260502000000",
        &i18n_options(),
    )
    .unwrap();
    assert!(
        !plan
            .warnings
            .iter()
            .any(|w| w.contains("state-transition controls")),
        "the controls are translated now: {:?}",
        plan.warnings
    );
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/orders.rs")).unwrap();

    assert!(
        routes.contains(
            "autumn_web::widgets::transition_controls_with_labels(&paths::transition_status("
        ),
        "the controls must take the labels variant:\n{routes}"
    );
    assert!(
        routes.contains(", csrf, csrf_field, &l_tr_status_labels))"),
        "the labels must be the trailing argument:\n{routes}"
    );
    for key in [
        "order.field.status.transitions",
        "order.field.status.transition.published",
        "order.field.status.transition.archived",
    ] {
        assert!(
            routes.contains(&format!("t!(locale, \"{key}\")")),
            "{key} must be looked up:\n{routes}"
        );
    }
    // Two edges end at `archived`; they share one button and one key.
    assert_eq!(
        routes
            .matches("order.field.status.transition.archived")
            .count(),
        1,
        "one key per target state, not per edge:\n{routes}"
    );

    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    assert!(
        ftl.contains("order.field.status.transitions = status transitions"),
        "{ftl}"
    );
    assert!(
        ftl.contains("order.field.status.transition.published = Mark as published"),
        "{ftl}"
    );
    assert!(
        ftl.contains("order.field.status.transition.archived = Mark as archived"),
        "{ftl}"
    );
}

/// #2227: the create and update handlers resolve each validator code
/// through the bundle, so the inline error reads in the same language as
/// the label above it.
#[test]
fn i18n_translates_the_inline_validation_messages() {
    let tmp = project_with_main(default_main());
    let mut options = i18n_options();
    options.model.validations = vec!["email=email".to_owned()];
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Contact",
        &["email:String".into()],
        "20260503000000",
        &options,
    )
    .unwrap();
    assert!(
        !plan
            .warnings
            .iter()
            .any(|w| w.contains("validation failed: <code>")),
        "the messages are translated now: {:?}",
        plan.warnings
    );
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/contacts.rs")).unwrap();

    assert!(
        routes.contains("form.into_changeset_with(|field, code| match (field, code) {"),
        "the handlers must pass a resolver:\n{routes}"
    );
    assert!(
        routes.contains(
            "(\"email\", \"email\") => Some(t!(locale, \"contact.field.email.error.email\")),"
        ),
        "one arm per (field, code) pair:\n{routes}"
    );
    assert!(
        routes.contains("_ => None,"),
        "an unlisted code must keep autumn-web's default:\n{routes}"
    );
    assert_eq!(
        routes.matches("form.into_changeset_with(").count(),
        2,
        "create and update both re-render the form:\n{routes}"
    );

    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    assert!(
        ftl.contains("contact.field.email.error.email = validation failed: email"),
        "the English default must be the text autumn-web renders today:\n{ftl}"
    );
}

/// A model with no rule has nothing to resolve, so the handler keeps the
/// plain call and the bundle gets no error key.
#[test]
fn i18n_leaves_an_unvalidated_model_on_the_plain_changeset_call() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Note",
        &["body:Text".into()],
        "20260503000001",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/notes.rs")).unwrap();
    assert!(
        routes.contains("form.into_changeset();") && !routes.contains("into_changeset_with("),
        "no rule means no resolver:\n{routes}"
    );
}

/// A rule that carries its own `message` never reaches the resolver —
/// autumn-web keeps that message — so an arm for it would record a key no
/// call site ever reads and no translator could verify.
#[test]
fn a_validator_rule_with_its_own_message_gets_no_resolver_arm() {
    assert_eq!(validator_code_for_rule("email"), Some("email"));
    assert_eq!(validator_code_for_rule("length(min = 5)"), Some("length"));
    assert_eq!(
        validator_code_for_rule("range(min = 0, max = 130)"),
        Some("range")
    );
    assert_eq!(
        validator_code_for_rule("length(min = 5, message = \"too short\")"),
        None
    );
    assert_eq!(validator_code_for_rule("email(message=\"nope\")"), None);
}

/// The one surface #2227 could not reach. `import_csv` calls its row
/// handler per line, away from the request, so the report an operator
/// reads keeps English messages. The flag warns about this instead of
/// leaving it to be found in production.
#[test]
fn i18n_says_so_when_the_csv_import_report_keeps_english_messages() {
    let tmp = project_with_main(default_main());
    let mut options = i18n_options();
    options.import = true;
    options.model.validations = vec!["email=email".to_owned()];
    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Contact",
        &["email:String".into()],
        "20260503000002",
        &options,
    )
    .unwrap();
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("CSV import report")),
        "no import warning in {:?}",
        plan.warnings
    );

    // Without the import surface there is no gap to name.
    let tmp2 = project_with_main(default_main());
    let mut no_import = i18n_options();
    no_import.model.validations = vec!["email=email".to_owned()];
    let plan2 = plan_scaffold_with_options(
        tmp2.path(),
        "Contact",
        &["email:String".into()],
        "20260503000003",
        &no_import,
    )
    .unwrap();
    assert!(
        !plan2
            .warnings
            .iter()
            .any(|w| w.contains("CSV import report")),
        "{:?}",
        plan2.warnings
    );
}

/// A standalone `autumn-<profile>.toml` is layered LAST, so it wins over
/// `autumn.toml` — and a project that keeps production config in one has no
/// `[profile.prod.i18n]` for the inline scan to find. Silence there is the
/// loudest failure: `.i18n_auto()` panics at startup on the missing bundle.
#[test]
fn i18n_warns_about_a_standalone_profile_override_file() {
    let tmp = project_with_main(default_main());
    fs::write(
        tmp.path().join("autumn-prod.toml"),
        "[i18n]\ndir = \"translations\"\ndefault_locale = \"fr\"\n",
    )
    .unwrap();

    let plan = plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &i18n_fields(),
        "20260504000000",
        &i18n_options(),
    )
    .unwrap();

    let warning = plan
        .warnings
        .iter()
        .find(|w| w.contains("autumn-prod.toml"))
        .unwrap_or_else(|| panic!("no profile-file warning in {:?}", plan.warnings));
    assert!(
        warning.contains("translations/fr.ftl"),
        "must name the bundle the deploy actually loads: {warning}"
    );
}

/// AC7: a refused transition is user-facing, and the error's own Display is
/// built in autumn-macros as hardcoded English — so the flash carries a
/// translated message instead of the error text.
#[test]
fn i18n_translates_the_rejected_transition_flash() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Order",
        &[
            "title:String".into(),
            "status:String:states(draft -> published, published -> archived)".into(),
        ],
        "20260506000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/orders.rs")).unwrap();
    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();

    assert!(
        routes.contains("flash.error(t!(locale, \"common.transition.rejected\"))"),
        "the rejection must come from the bundle:\n{routes}"
    );
    assert!(
        !routes.contains("flash.error(err.to_string())"),
        "the English error text must not reach the flash:\n{routes}"
    );
    assert!(ftl.contains("common.transition.rejected = "), "{ftl}");
}

/// Without the flag the flash is the error's own text, as before.
#[test]
fn without_i18n_the_rejected_transition_flash_is_the_error() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Order",
        &[
            "title:String".into(),
            "status:String:states(draft -> published, published -> archived)".into(),
        ],
        "20260506000000",
        &ScaffoldOptions::default(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/orders.rs")).unwrap();
    assert!(routes.contains("flash.error(err.to_string())"), "{routes}");
}

/// AC7: the conflict banner is what an author reads at the moment their
/// save is rejected — the last place to fall back to English.
#[test]
fn i18n_translates_the_lock_conflict_banner() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260505000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();

    assert!(
        routes.contains("t!(locale, \"common.lock.conflict\")"),
        "the banner must come from the bundle:\n{routes}"
    );
    assert!(
        !routes.contains("\"This record was changed by someone else"),
        "the English literal must be gone:\n{routes}"
    );
    assert!(
        ftl.contains("common.lock.conflict = This record was changed"),
        "{ftl}"
    );
}

/// AC7: the duplicate-value error is shown to whoever submitted the form,
/// so it is view text too. It cannot ride in `UNIQUE_CONSTRAINTS` — a
/// `const` is evaluated before any request has a locale — so the const
/// keeps the mapping and the message is resolved in the handler.
#[test]
fn i18n_translates_the_unique_violation_message() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String:unique".into()],
        "20260503000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();

    assert!(
        routes.contains("vec![t!(locale, \"common.error.taken\")]"),
        "the message must be resolved per request:\n{routes}"
    );
    assert!(
        ftl.contains("common.error.taken = has already been taken"),
        "{ftl}"
    );
    // The const still carries the constraint -> field mapping; only the
    // message slot stops being the thing rendered.
    assert!(routes.contains("const UNIQUE_CONSTRAINTS"), "{routes}");
}

/// #2439: the framework reads the NUL field error from the bundle. An
/// `--i18n` scaffold ships the catalog entry. No view uses it.
#[test]
fn i18n_scaffold_ships_the_nul_message_key() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260503000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    assert!(
        ftl.contains("common.error.nul_character = Cannot contain the NUL character (0x00)"),
        "{ftl}"
    );
}

/// Without the flag the whole path is byte-for-byte as it was, including
/// the binding name.
#[test]
fn without_i18n_the_unique_violation_message_is_the_const_text() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String:unique".into()],
        "20260503000000",
        &ScaffoldOptions::default(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    assert!(routes.contains("vec![message.to_string()]"), "{routes}");
    assert!(
        routes.contains("if let Some((field, message)) ="),
        "{routes}"
    );
}

/// AC7: the attachment meta span is view text like any other.
///
/// `attachment_link` renders `(image/png, 17 bytes)` beside the download
/// link on both the show and edit pages. The media type and the count are
/// data, but the parentheses, the comma and the unit noun are language — so
/// the whole pattern comes from the bundle and the two values interpolate
/// as Fluent arguments. Left hardcoded, every non-English scaffold with an
/// attachment column renders a stray English "bytes".
#[test]
fn i18n_translates_the_attachment_size_meta() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "cover:Attachment".into()],
        "20260430000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();

    assert!(
        !routes.contains("\" bytes)\""),
        "the size suffix must not stay hardcoded English:\n{routes}"
    );
    assert!(
        routes.contains("t!(locale, \"common.attachment.meta\""),
        "the meta span must come from the bundle:\n{routes}"
    );
    assert!(
        ftl.contains("common.attachment.meta = ({ $media }, { $size } bytes)"),
        "the pattern a translator reorders must be the whole span:\n{ftl}"
    );
    // The helper cannot reach a `Locale` it was not handed, and both call
    // sites are handlers that hold one.
    assert!(
        routes.contains("locale: &autumn_web::i18n::Locale,"),
        "`attachment_link` must take the locale under `--i18n`:\n{routes}"
    );
    assert!(
        routes.contains("attachment_link(&locale, Some(blob)")
            && routes.contains("attachment_link(&locale, row.cover.as_ref()"),
        "both the edit and show call sites must pass it:\n{routes}"
    );
}

/// The same scaffold WITHOUT the flag keeps the helper exactly as it was —
/// the flag's byte-for-byte promise covers this seam too.
#[test]
fn without_i18n_the_attachment_meta_stays_a_plain_literal() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "cover:Attachment".into()],
        "20260430000000",
        &ScaffoldOptions::default(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains("\"(\" (blob.content_type) \", \" (blob.byte_size) \" bytes)\""),
        "the non-i18n meta span must be untouched:\n{routes}"
    );
    assert!(
        !routes.contains("autumn_web::i18n::Locale"),
        "no locale plumbing without the flag:\n{routes}"
    );
    assert!(
        routes.contains("attachment_link(Some(blob)"),
        "the call sites must keep their original arity:\n{routes}"
    );
}

/// AC4/AC7: every referenced key exists in the emitted `en.ftl`, and the
/// file carries no key the views never reference (which `autumn i18n check`
/// would report as unused), except the one key that the framework looks up.
#[test]
fn i18n_en_ftl_matches_the_referenced_key_set_exactly() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &i18n_fields(),
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();

    let referenced: BTreeSet<String> = t_macro_keys(&routes).into_iter().collect();
    let defined = ftl_keys(&ftl);
    assert!(!referenced.is_empty(), "expected `t!` keys in:\n{routes}");
    let missing: Vec<_> = referenced.difference(&defined).collect();
    assert!(
        missing.is_empty(),
        "keys referenced but not defined in en.ftl: {missing:?}\n{ftl}"
    );
    // The framework looks up this key. No view names it (#2439).
    let unused: Vec<_> = defined.difference(&referenced).collect();
    assert_eq!(
        unused,
        ["common.error.nul_character"],
        "keys defined in en.ftl but never referenced:\n{routes}"
    );
    // English values, so an `en` app reads exactly like the plain scaffold.
    assert!(ftl.contains("common.create = Create"), "{ftl}");
    assert!(ftl.contains("common.save = Save"), "{ftl}");
    assert!(ftl.contains("common.back = Back to list"), "{ftl}");
    assert!(ftl.contains("post.new = New Post"), "{ftl}");
    assert!(ftl.contains("post.field.title = Title"), "{ftl}");
    assert!(
        ftl.contains("post.field.author_name = Author Name"),
        "{ftl}"
    );
}

/// AC3: every view-rendering handler takes the `Locale` extractor so the
/// macro has a `locale` in scope.
#[test]
fn i18n_view_handlers_take_the_locale_extractor() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &i18n_fields(),
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains("use autumn_web::i18n::Locale;"),
        "routes must import the extractor:\n{routes}"
    );
    for handler in [
        "pub async fn index(",
        "pub async fn show(",
        "pub async fn new_form(",
        "pub async fn edit_form(",
        "pub async fn create(",
        "pub async fn update(",
    ] {
        let start = routes
            .find(handler)
            .unwrap_or_else(|| panic!("missing handler `{handler}`:\n{routes}"));
        let sig_end = routes[start..].find(") ->").unwrap_or_else(|| {
            panic!("unterminated signature for `{handler}`");
        });
        let sig = &routes[start..start + sig_end];
        assert!(
            sig.contains("locale: Locale"),
            "`{handler}` must take the Locale extractor, got:\n{sig}"
        );
    }
    // The extractor must precede any body-consuming extractor — axum only
    // allows one `FromRequest` argument, and it has to be last.
    if let Some(start) = routes.find("pub async fn create(") {
        let sig = &routes[start..start + routes[start..].find(") ->").unwrap()];
        let locale_at = sig.find("locale: Locale").unwrap();
        if let Some(body_at) = sig.find("body: Bytes") {
            assert!(locale_at < body_at, "Locale must precede the body:\n{sig}");
        }
    }
}

/// AC3: the `--api` (JSON) path is unaffected — no labels to translate, so
/// no `t!` calls, no `Locale` extractor, and no `.ftl` stub.
#[test]
fn i18n_api_scaffold_output_is_unaffected() {
    let fields = i18n_fields();
    let tmp_plain = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp_plain.path(),
        "Post",
        &fields,
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let tmp_i18n = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp_i18n.path(),
        "Post",
        &fields,
        "20260427000000",
        &ScaffoldOptions {
            api: true,
            i18n: true,
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    for rel in [
        "src/models/post.rs",
        "src/repositories/post.rs",
        "Cargo.toml",
    ] {
        let a = fs::read_to_string(tmp_plain.path().join(rel)).unwrap();
        let b = fs::read_to_string(tmp_i18n.path().join(rel)).unwrap();
        assert_eq!(a, b, "`--api --i18n` must not change `{rel}`");
    }
    assert!(
        !tmp_i18n.path().join("i18n/en.ftl").exists(),
        "an `--api` scaffold references no labels, so it writes no `.ftl`"
    );
}

/// AC5: shared chrome keys are emitted once and reused — a second resource
/// adds only its own nouns, never a duplicate `common.*` entry.
#[test]
fn i18n_common_chrome_keys_are_emitted_once_across_resources() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into()],
        "20260427000001",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    assert_eq!(
        ftl.matches("common.create =").count(),
        1,
        "shared chrome must be emitted exactly once:\n{ftl}"
    );
    assert_eq!(ftl.matches("common.back =").count(), 1, "{ftl}");
    let keys = ftl_keys(&ftl);
    assert!(keys.contains("post.field.title"), "{ftl}");
    assert!(keys.contains("comment.field.body"), "{ftl}");
    assert!(
        !keys.iter().any(|k| k.starts_with("comment.create")),
        "chrome must not be duplicated per model:\n{ftl}"
    );
}

/// AC4: an `en.ftl` the user has already translated survives regeneration —
/// existing values are never rewritten, only missing keys are appended.
#[test]
fn i18n_merges_into_an_existing_en_ftl_without_clobbering_values() {
    let tmp = project_with_main(default_main());
    fs::create_dir_all(tmp.path().join("i18n")).unwrap();
    fs::write(
        tmp.path().join("i18n/en.ftl"),
        "# hand-written\nwelcome.title = Welcome\ncommon.create = Add\n",
    )
    .unwrap();

    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    assert!(ftl.contains("welcome.title = Welcome"), "{ftl}");
    assert!(
        ftl.contains("common.create = Add"),
        "an existing value must not be rewritten:\n{ftl}"
    );
    assert!(!ftl.contains("common.create = Create"), "{ftl}");
    assert!(ftl.contains("post.field.title = Title"), "{ftl}");
}

/// AC4 ("zero further config"): the generated app actually resolves the
/// keys — the `i18n` feature is on, `[i18n]` is configured, and the builder
/// loads the bundle.
#[test]
fn i18n_wires_the_project_so_keys_resolve_with_no_further_config() {
    let tmp = project_with_main(default_main());
    fs::write(tmp.path().join("autumn.toml"), "[server]\nport = 3000\n").unwrap();
    // A real `autumn new` project declares autumn-web; the bare fixture does
    // not, and a feature cannot be added to a dependency that isn't there.
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n",
    )
    .unwrap();
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("\"i18n\""),
        "the `i18n` feature must be enabled:\n{cargo}"
    );
    let toml = fs::read_to_string(tmp.path().join("autumn.toml")).unwrap();
    assert!(toml.contains("[i18n]"), "{toml}");
    assert!(toml.contains("default_locale = \"en\""), "{toml}");
    let main_rs = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        main_rs.contains(".i18n_auto()"),
        "the builder must load the bundle:\n{main_rs}"
    );
}

/// AC1: `--i18n` composes with `--searchable` and `--soft-delete`; the
/// strings those variants add are translated too.
#[test]
fn i18n_composes_with_searchable_and_soft_delete() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
        &ScaffoldOptions {
            i18n: true,
            model: ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                soft_delete: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();
    let ftl = fs::read_to_string(tmp.path().join("i18n/en.ftl")).unwrap();
    let referenced: BTreeSet<String> = t_macro_keys(&routes).into_iter().collect();
    let defined = ftl_keys(&ftl);
    assert!(
        referenced.difference(&defined).next().is_none(),
        "searchable+trash keys must all be defined:\n{ftl}"
    );
    assert!(
        !routes.contains("\"Search Posts\""),
        "the search page's strings must be translated:\n{routes}"
    );
    assert!(
        !routes.contains("\"Restore\"") && !routes.contains("\"Trash is empty.\""),
        "the trash view's strings must be translated:\n{routes}"
    );
}

/// The variants whose views render outside a request handler (`--live`'s
/// SSE fragment) or through a separate nested renderer are refused up front
/// rather than silently emitting English under an i18n flag.
#[test]
fn i18n_rejects_the_view_variants_it_cannot_translate() {
    for (label, options) in [
        (
            "--live",
            ScaffoldOptions {
                i18n: true,
                live: true,
                ..Default::default()
            },
        ),
        (
            "--live-validation",
            ScaffoldOptions {
                i18n: true,
                live_validation: true,
                ..Default::default()
            },
        ),
        (
            "--belongs-to",
            ScaffoldOptions {
                i18n: true,
                belongs_to: Some("Post".into()),
                ..Default::default()
            },
        ),
    ] {
        let tmp = project_with_main(default_main());
        let err = plan_scaffold_with_options(
            tmp.path(),
            "Comment",
            &["body:Text".into()],
            "20260427000000",
            &options,
        )
        .unwrap_err();
        assert!(
            matches!(err, GenerateError::Config(_)),
            "{label}: expected a Config error, got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("--i18n") && msg.contains(label),
            "{label}: the error must name both flags: {msg}"
        );
    }
}

/// AC1/AC2: the `--belongs-to` refusal has to hold for nesting this run
/// INFERRED as well as nesting it was told about.
///
/// `--belongs-to` is typed once, when the relationship is created; the
/// ordinary "I changed a field, re-scaffold it" run does not repeat it, and
/// [`super::nested::resolve`] deliberately recovers the relationship from
/// the markers in the parent's routes file so the two sides cannot drift
/// apart. That recovery has to reach the refusal too: otherwise
/// `generate … --force --i18n` on an existing child is accepted, and emits
/// nested views whose heading, empty state, add button, and parent backlink
/// are still hardcoded English — a half-translated module, which is exactly
/// what refusing `--belongs-to` outright exists to prevent.
#[test]
fn i18n_is_refused_for_nesting_recovered_from_the_parents_markers() {
    let tmp = project_with_scaffolded_parent();
    nested_comment_plan(&tmp).execute(Flags::default()).unwrap();

    // No `belongs_to` here — exactly what a forgetful `--force --i18n`
    // re-scaffold looks like on the command line.
    let err = plan_scaffold_with_options(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260429000000",
        &ScaffoldOptions {
            i18n: true,
            ..ScaffoldOptions::default()
        },
    )
    .unwrap_err();

    assert!(
        matches!(err, GenerateError::Config(_)),
        "expected a Config error, got {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("--i18n") && msg.contains("posts.rs"),
        "the refusal must name the flag and the evidence it was recovered from: {msg}"
    );
}

/// AC2: per-field labels flow through one key per field, used by the index
/// column header, the show property row, and the form control alike.
#[test]
fn i18n_field_labels_share_one_key_per_field() {
    let tmp = project_with_main(default_main());
    plan_scaffold_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "author_name:String".into()],
        "20260427000000",
        &i18n_options(),
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/posts.rs")).unwrap();

    assert!(
        routes.contains(".override_label(\"title\", t!(locale, \"post.field.title\"))"),
        "form controls must relabel through the field key:\n{routes}"
    );
    assert!(
        routes.matches("\"post.field.author_name\"").count() >= 3,
        "the field key must serve index, show, and form:\n{routes}"
    );
}

/// Regenerating a scaffold without a flag releases the `autumn-web`
/// feature that flag enabled (issue #2328).
mod feature_release {
    use super::*;

    const CARGO: &str = "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.7.0\"\n";

    fn project() -> TempDir {
        let tmp = project_with_main(default_main());
        fs::write(tmp.path().join("Cargo.toml"), CARGO).unwrap();
        tmp
    }

    fn run(tmp: &TempDir, name: &str, fields: &[&str], options: &ScaffoldOptions) {
        let tokens: Vec<String> = fields.iter().map(|f| (*f).to_owned()).collect();
        plan_scaffold_with_options(tmp.path(), name, &tokens, "20260827000000", options)
            .unwrap()
            .execute(Flags {
                force: true,
                ..Flags::default()
            })
            .unwrap();
    }

    fn autumn_web_line(tmp: &TempDir) -> String {
        fs::read_to_string(tmp.path().join("Cargo.toml"))
            .unwrap()
            .lines()
            .find(|l| l.starts_with("autumn-web"))
            .unwrap()
            .to_owned()
    }

    fn searchable() -> ScaffoldOptions {
        ScaffoldOptions {
            model: ModelOptions {
                searchable: vec!["title".to_owned()],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn importing() -> ScaffoldOptions {
        ScaffoldOptions {
            import: true,
            ..Default::default()
        }
    }

    const POST: &[&str] = &["title:String", "body:Text"];

    // ── Widget families (#3408) ─────────────────────────────────────

    /// The index wraps its list in `bulk_actions_form`, which needs
    /// `widgets-workflow`. An app without default features must get it.
    #[test]
    fn an_html_scaffold_enables_widgets_workflow() {
        let tmp = project();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let line = autumn_web_line(&tmp);
        assert!(line.contains("widgets-workflow"), "{line}");
        assert!(!line.contains("widgets-search"), "{line}");
    }

    /// A searchable index renders `active_search_input`, which needs
    /// `widgets-search`.
    #[test]
    fn a_searchable_scaffold_enables_widgets_search() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        assert!(
            autumn_web_line(&tmp).contains("widgets-search"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn dropping_searchable_releases_widgets_search() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let line = autumn_web_line(&tmp);
        assert!(!line.contains("widgets-search"), "{line}");
        assert!(line.contains("widgets-workflow"), "{line}");
    }

    /// An `--api` scaffold renders no widget, so it adds no family.
    #[test]
    fn an_api_scaffold_enables_no_widget_family() {
        let tmp = project();
        let api = ScaffoldOptions {
            api: true,
            ..searchable()
        };
        run(&tmp, "Post", POST, &api);
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(!cargo.contains("widgets-"), "{cargo}");
    }

    #[test]
    fn dropping_searchable_releases_htmx() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        assert!(autumn_web_line(&tmp).contains("htmx"));
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            !autumn_web_line(&tmp).contains("htmx"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn dropping_import_releases_multipart_and_keeps_csv() {
        let tmp = project();
        run(&tmp, "Post", POST, &importing());
        assert!(autumn_web_line(&tmp).contains("multipart"));
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let line = autumn_web_line(&tmp);
        assert!(!line.contains("multipart"), "{line}");
        assert!(line.contains("csv"), "the export still needs csv: {line}");
    }

    #[test]
    fn dropping_attachment_releases_storage_and_multipart() {
        let tmp = project();
        run(
            &tmp,
            "Post",
            &["title:String", "cover:attachment"],
            &ScaffoldOptions::default(),
        );
        assert!(autumn_web_line(&tmp).contains("storage"));
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let line = autumn_web_line(&tmp);
        assert!(
            !line.contains("storage") && !line.contains("multipart"),
            "{line}"
        );
    }

    #[test]
    fn dropping_richtext_releases_markdown() {
        let tmp = project();
        run(
            &tmp,
            "Post",
            &["title:String", "body:richtext"],
            &ScaffoldOptions::default(),
        );
        assert!(autumn_web_line(&tmp).contains("markdown"));
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            !autumn_web_line(&tmp).contains("markdown"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn going_live_releases_csv() {
        let tmp = project();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(autumn_web_line(&tmp).contains("csv"));
        let live = ScaffoldOptions {
            live: true,
            ..Default::default()
        };
        run(&tmp, "Post", POST, &live);
        assert!(
            !autumn_web_line(&tmp).contains("csv"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_feature_a_sibling_scaffold_uses() {
        let tmp = project();
        run(&tmp, "Note", POST, &importing());
        run(&tmp, "Post", POST, &importing());
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("multipart"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_htmx_when_a_sibling_route_exists() {
        let tmp = project();
        run(&tmp, "Note", POST, &searchable());
        run(&tmp, "Post", POST, &searchable());
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("htmx"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_feature_hand_written_code_uses() {
        let tmp = project();
        run(&tmp, "Post", POST, &importing());
        fs::write(
            tmp.path().join("src/upload.rs"),
            "pub async fn up(_m: autumn_web::extract::Multipart) {}\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("multipart"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn plan_edits_cargo_toml_but_leaves_the_disk_alone() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        let plan = plan_scaffold_with_options(
            tmp.path(),
            "Post",
            &POST.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>(),
            "20260827000000",
            &ScaffoldOptions::default(),
        )
        .unwrap();
        let edit = plan.actions.iter().find_map(|a| match a {
            Action::Modify { path, contents } if path.ends_with("Cargo.toml") => Some(contents),
            _ => None,
        });
        assert!(!edit.expect("a Cargo.toml edit").contains("htmx"));
        assert!(autumn_web_line(&tmp).contains("htmx"));
    }

    #[test]
    fn keeps_storage_for_a_sibling_attachment_scaffold() {
        let tmp = project();
        let with_file = ["title:String", "cover:attachment"];
        run(&tmp, "Note", &with_file, &ScaffoldOptions::default());
        run(&tmp, "Post", &with_file, &ScaffoldOptions::default());
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("storage"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_markdown_and_csv_for_hand_written_code() {
        let tmp = project();
        run(
            &tmp,
            "Post",
            &["title:String", "body:richtext"],
            &ScaffoldOptions::default(),
        );
        fs::write(
            tmp.path().join("src/hand.rs"),
            "use autumn_web::extract::Csv;\n\
                 pub fn a(_c: Csv<Vec<u8>>) { let _ = autumn_web::markdown::render(\"x\"); }\n",
        )
        .unwrap();
        let live = ScaffoldOptions {
            live: true,
            ..Default::default()
        };
        run(&tmp, "Post", POST, &live);
        let kept = autumn_web_line(&tmp);
        assert!(kept.contains("markdown") && kept.contains("csv"), "{kept}");
    }

    #[test]
    fn keeps_multipart_when_only_the_import_is_dropped() {
        let tmp = project();
        let with_file = ["title:String", "cover:attachment"];
        run(&tmp, "Post", &with_file, &importing());
        run(&tmp, "Post", &with_file, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("multipart"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_htmx_for_code_outside_the_routes_dir() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        fs::create_dir_all(tmp.path().join("src/channels")).unwrap();
        fs::write(
            tmp.path().join("src/channels/chat.rs"),
            "pub const J: &str = autumn_web::htmx::HTMX_JS_PATH;\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("htmx"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn dropping_live_releases_ws() {
        let tmp = project();
        let live = ScaffoldOptions {
            live: true,
            ..Default::default()
        };
        run(&tmp, "Post", POST, &live);
        assert!(autumn_web_line(&tmp).contains("ws"));
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            !autumn_web_line(&tmp).contains("\"ws\""),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn a_hand_made_model_is_not_a_scaffold_to_regenerate() {
        let tmp = project();
        fs::write(
            tmp.path().join("Cargo.toml"),
            CARGO.replace(
                "autumn-web = \"0.7.0\"",
                "autumn-web = { version = \"0.7.0\", features = [\"htmx\"] }",
            ),
        )
        .unwrap();
        fs::create_dir_all(tmp.path().join("src/models")).unwrap();
        fs::write(tmp.path().join("src/models/post.rs"), "// by hand\n").unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("htmx"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_a_feature_an_example_uses() {
        let tmp = project();
        fs::create_dir_all(tmp.path().join("examples")).unwrap();
        fs::write(
            tmp.path().join("examples/demo.rs"),
            "use autumn_web::storage::Blob;\nfn main() {}\n",
        )
        .unwrap();
        let with_file = ["title:String", "cover:attachment"];
        run(&tmp, "Post", &with_file, &ScaffoldOptions::default());
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("storage"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_htmx_for_a_sibling_route_that_names_no_marker() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        fs::write(
            tmp.path().join("src/routes/hand.rs"),
            "pub fn a() { let _ = autumn_web::htmx::OobSwap::default(); }\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("htmx"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_ws_for_code_that_uses_the_prelude_types() {
        let tmp = project();
        let live = ScaffoldOptions {
            live: true,
            ..Default::default()
        };
        run(&tmp, "Post", POST, &live);
        fs::write(
            tmp.path().join("src/support.rs"),
            "use autumn_web::prelude::*;\npub fn a(_c: Channels) {}\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("\"ws\""),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_htmx_when_default_features_are_off() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        fs::write(
            tmp.path().join("Cargo.toml"),
            cargo.replace("features = [", "default-features = false, features = ["),
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("htmx"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn dropping_an_attachment_from_an_api_scaffold_releases_storage() {
        let tmp = project();
        let api = ScaffoldOptions {
            api: true,
            ..Default::default()
        };
        run(&tmp, "Post", &["title:String", "cover:attachment"], &api);
        assert!(autumn_web_line(&tmp).contains("storage"));
        run(&tmp, "Post", POST, &api);
        let line = autumn_web_line(&tmp);
        assert!(
            !line.contains("storage") && !line.contains("multipart"),
            "{line}"
        );
    }

    #[test]
    fn keeps_ws_for_a_resumable_sse_route() {
        let tmp = project();
        let live = ScaffoldOptions {
            live: true,
            ..Default::default()
        };
        run(&tmp, "Post", POST, &live);
        fs::write(
            tmp.path().join("src/support.rs"),
            "pub use autumn_web::sse::stream_resumable;\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("\"ws\""),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn another_dependency_with_default_features_off_does_not_pin_htmx() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        fs::write(
            tmp.path().join("Cargo.toml"),
            format!("{cargo}serde = {{ version = \"1\", default-features = false }}\n"),
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            !autumn_web_line(&tmp).contains("htmx"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn a_feature_the_old_files_never_used_is_not_released() {
        let tmp = project();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        fs::write(
            tmp.path().join("Cargo.toml"),
            cargo.replace("features = [", "features = [\"multipart\", "),
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("multipart"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_htmx_for_a_multiline_autumn_web_entry_without_defaults() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        fs::write(
                tmp.path().join("Cargo.toml"),
                "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = {\n    version = \"0.7.0\",\n    \
                 default-features = false,\n    features = [\"maud\", \"csv\", \"htmx\"],\n}\n",
            )
            .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(cargo.contains("htmx"), "{cargo}");
    }

    #[test]
    fn keeps_a_feature_a_pathed_cargo_target_uses() {
        let tmp = project();
        let with_file = ["title:String", "cover:attachment"];
        run(&tmp, "Post", &with_file, &ScaffoldOptions::default());
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        fs::write(
            tmp.path().join("Cargo.toml"),
            format!("{cargo}\n[[bin]]\nname = \"srv\"\npath = \"cmd/server.rs\"\n"),
        )
        .unwrap();
        fs::create_dir_all(tmp.path().join("cmd")).unwrap();
        fs::write(
            tmp.path().join("cmd/server.rs"),
            "use autumn_web::storage::Blob;\nfn main() {}\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(cargo.contains("storage"), "{cargo}");
    }

    #[test]
    fn keeps_storage_while_autumn_toml_configures_it() {
        let tmp = project();
        let with_file = ["title:String", "cover:attachment"];
        run(&tmp, "Post", &with_file, &ScaffoldOptions::default());
        fs::write(
            tmp.path().join("autumn.toml"),
            "[storage]\nbackend = \"local\"\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("storage"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_storage_while_dot_env_configures_it() {
        let tmp = project();
        let with_file = ["title:String", "cover:attachment"];
        run(&tmp, "Post", &with_file, &ScaffoldOptions::default());
        fs::write(tmp.path().join(".env"), "AUTUMN_STORAGE__BACKEND=local\n").unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("storage"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_ws_for_a_channels_module_use() {
        let tmp = project();
        let live = ScaffoldOptions {
            live: true,
            ..Default::default()
        };
        run(&tmp, "Post", POST, &live);
        fs::write(
            tmp.path().join("src/support.rs"),
            "use autumn_web::channels::Sender;\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("\"ws\""),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_storage_while_a_profile_overlay_configures_it() {
        let tmp = project();
        let with_file = ["title:String", "cover:attachment"];
        run(&tmp, "Post", &with_file, &ScaffoldOptions::default());
        fs::write(
            tmp.path().join("autumn-prod.toml"),
            "[storage]\nbackend = \"s3\"\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("storage"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn keeps_htmx_for_a_workspace_inherited_autumn_web() {
        let tmp = project();
        run(&tmp, "Post", POST, &searchable());
        fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\n\n[dependencies]\n\
                 autumn-web = { workspace = true, features = [\"maud\", \"csv\", \"htmx\"] }\n",
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(cargo.contains("htmx"), "{cargo}");
    }

    #[test]
    fn keeps_csv_for_the_root_reexport() {
        let tmp = project();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        fs::write(
            tmp.path().join("src/support.rs"),
            "pub fn a(r: Vec<u8>) { let _ = autumn_web::Csv(r); }\n",
        )
        .unwrap();
        let live = ScaffoldOptions {
            live: true,
            ..Default::default()
        };
        run(&tmp, "Post", POST, &live);
        assert!(
            autumn_web_line(&tmp).contains("csv"),
            "{}",
            autumn_web_line(&tmp)
        );
    }

    #[test]
    fn a_first_run_keeps_a_hand_added_feature() {
        let tmp = project();
        fs::write(
            tmp.path().join("Cargo.toml"),
            CARGO.replace(
                "autumn-web = \"0.7.0\"",
                "autumn-web = { version = \"0.7.0\", features = [\"multipart\"] }",
            ),
        )
        .unwrap();
        run(&tmp, "Post", POST, &ScaffoldOptions::default());
        assert!(
            autumn_web_line(&tmp).contains("multipart"),
            "{}",
            autumn_web_line(&tmp)
        );
    }
}

/// The scaffold reuses the model plan, and the model plan already adds the
/// shared `comments` migration. Plan it once, and warn once.
#[test]
fn a_commentable_scaffold_plans_the_shared_table_once() {
    let tmp = project_with_main(default_main());
    let plan = plan_scaffold(
        tmp.path(),
        "Post",
        &["title:String".into(), "comments:commentable".into()],
        "20260427000000",
    )
    .unwrap();
    let shared_up = plan
        .actions
        .iter()
        .filter(|action| {
            action
                .path()
                .ends_with("migrations/202604270000002_create_comments/up.sql")
        })
        .count();
    assert_eq!(shared_up, 1, "the shared migration is planned once");
    let added = plan
        .warnings
        .iter()
        .filter(|warning| warning.starts_with("Added the shared `comments` table"))
        .count();
    assert_eq!(added, 1, "{:#?}", plan.warnings);
    assert!(
        plan.warnings
            .iter()
            .any(|warning| warning.contains("autumn_web::commentable::router")),
        "the scaffold still says how to mount the routes:\n{:#?}",
        plan.warnings
    );
}
