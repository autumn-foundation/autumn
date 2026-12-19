//! `references` fields, including self-references.

use super::*;

// ── references field type (issue #1026) ────────────────────────────────

#[test]
fn references_field_emits_i64_struct_field_fk_constraint_and_index() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "post:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/comment.rs")).unwrap();
    assert!(
        model.contains("pub post_id: i64,"),
        "references field must render as i64: {model}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_comments/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("post_id BIGINT NOT NULL REFERENCES posts(id)"),
        "up.sql must emit the FK column + constraint: {up}"
    );
    assert!(
        up.contains("CREATE INDEX idx_comments_post_id ON comments (post_id);"),
        "up.sql must emit an automatic FK index: {up}"
    );

    let down = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_comments/down.sql"),
    )
    .unwrap();
    assert!(
        down.contains("DROP TABLE comments"),
        "down.sql drops the whole table, cleanly reversing the FK/index/column: {down}"
    );

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("post_id -> Int8,"),
        "schema.rs must use Int8 for the FK column: {schema}"
    );
}

#[test]
fn nullable_references_field_emits_option_i64() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references?".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/comment.rs")).unwrap();
    assert!(
        model.contains("pub post_id: Option<i64>,"),
        "nullable references field must render as Option<i64>: {model}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_comments/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("post_id BIGINT NULL REFERENCES posts(id)"),
        "{up}"
    );
}

#[test]
fn references_field_warns_when_target_model_is_missing() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert_eq!(plan.warnings.len(), 1, "warnings: {:?}", plan.warnings);
    assert!(plan.warnings[0].contains("post"));
    assert!(plan.warnings[0].contains("posts"));
}

#[test]
fn references_field_no_warning_when_target_model_exists() {
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(models_dir.join("post.rs"), "// existing Post model\n").unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings.is_empty(),
        "no warning expected once src/models/post.rs exists: {:?}",
        plan.warnings
    );
}

#[test]
fn no_references_field_means_no_warnings() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(plan.warnings.is_empty());
}

#[test]
fn references_field_errors_when_target_model_has_uuid_pk() {
    // A BIGINT FK against a UUID PRIMARY KEY fails at `autumn migrate` with an opaque
    // Postgres error, so generation fails first.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
        models_dir.join("post.rs"),
        "#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: uuid::Uuid,\n}\n",
    )
    .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("post"), "error should name the field: {msg}");
    assert!(
        msg.contains("UUID"),
        "error should explain the UUID PK mismatch: {msg}"
    );
}

#[test]
fn references_field_no_error_when_target_model_has_bigserial_pk() {
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
        models_dir.join("post.rs"),
        "#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: i64,\n}\n",
    )
    .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(plan.warnings.is_empty());
}

#[test]
fn references_field_no_warning_when_target_declared_in_single_file_models_rs() {
    // The single-file `src/models.rs` layout is valid too and must not warn "model not
    // found".
    let tmp = project();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
            tmp.path().join("src/models.rs"),
            "use crate::schema::posts;\n\n#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: i64,\n}\n",
        )
        .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings.is_empty(),
        "no warning expected once Post is declared in src/models.rs: {:?}",
        plan.warnings
    );
}

#[test]
fn references_field_no_warning_for_grouped_schema_import_in_single_file_models_rs() {
    // Multi-model `src/models.rs` files often group schema imports
    // (`use crate::schema::{comments, posts, users};`); that still declares Post.
    let tmp = project();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/models.rs"),
        "use crate::schema::{comments, posts, subreddits, users, votes};\n\n\
             #[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: i64,\n}\n",
    )
    .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings.is_empty(),
        "grouped schema import must be recognized: {:?}",
        plan.warnings
    );
}

#[test]
fn references_field_detects_uuid_pk_with_grouped_schema_import() {
    // Same grouped-import layout, but the target model has a UUID PK —
    // the hard error must still fire, not be silently skipped.
    let tmp = project();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/models.rs"),
        "use crate::schema::{comments, posts};\n\n\
             #[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: uuid::Uuid,\n}\n",
    )
    .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_grouped_schema_import_not_confused_by_table_name_prefix() {
    // Only `posts_tags` is grouped-imported — `posts` must not match.
    let tmp = project();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/models.rs"),
        "use crate::schema::{posts_tags, users};\n\n\
             #[autumn_web::model]\npub struct PostsTag {\n    #[id]\n    pub id: i64,\n}\n",
    )
    .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert_eq!(
        plan.warnings.len(),
        1,
        "'posts_tags' in a grouped import must not satisfy a reference to 'posts': {:?}",
        plan.warnings
    );
}

#[test]
fn references_field_no_warning_for_multiline_grouped_schema_import() {
    // rustfmt commonly wraps long grouped imports across lines.
    let tmp = project();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/models.rs"),
        "use crate::schema::{\n    comments,\n    posts,\n    users,\n};\n\n\
             #[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: i64,\n}\n",
    )
    .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings.is_empty(),
        "multi-line grouped schema import must be recognized: {:?}",
        plan.warnings
    );
}

#[test]
fn references_field_still_warns_when_single_file_models_rs_lacks_the_model() {
    // An unrelated `src/models.rs` (e.g. only declaring `User`) must not
    // be mistaken for a `Post` declaration.
    let tmp = project();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
            tmp.path().join("src/models.rs"),
            "use crate::schema::users;\n\n#[autumn_web::model]\npub struct User {\n    #[id]\n    pub id: i64,\n}\n",
        )
        .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert_eq!(plan.warnings.len(), 1, "warnings: {:?}", plan.warnings);
}

#[test]
fn references_field_not_confused_by_table_name_prefix_in_single_file_models_rs() {
    // Only `posts_tags` is declared; `posts` is a string prefix of it and must not match.
    let tmp = project();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
            tmp.path().join("src/models.rs"),
            "use crate::schema::posts_tags;\n\n#[autumn_web::model]\npub struct PostsTag {\n    #[id]\n    pub id: i64,\n}\n",
        )
        .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert_eq!(
        plan.warnings.len(),
        1,
        "'posts_tags' must not satisfy a reference to 'posts': {:?}",
        plan.warnings
    );
}

#[test]
fn references_field_detects_uuid_pk_even_when_id_field_is_renamed() {
    // `#[model]` finds the primary key by `#[id]`, not by the name `id`, and a generated
    // model is ordinary user code that may rename it.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
        models_dir.join("post.rs"),
        "#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub uid: uuid::Uuid,\n}\n",
    )
    .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_not_confused_by_an_unrelated_field_literally_named_id() {
    // The real primary key is `pk: i64`; an unrelated field happens to be
    // named `id` and typed `uuid::Uuid`. Only the `#[id]`-tagged field
    // should be inspected.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
            models_dir.join("post.rs"),
            "#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub pk: i64,\n    pub id: uuid::Uuid,\n}\n",
        )
        .unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings.is_empty(),
        "an unrelated field named 'id' must not trigger a false UUID-PK error: {:?}",
        plan.warnings
    );
}

#[test]
fn references_field_detects_unqualified_uuid_type() {
    // `use uuid::Uuid;` + `pub id: Uuid,` is a common hand-edit and is still a UUID PK.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
            models_dir.join("post.rs"),
            "use uuid::Uuid;\n\n#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: Uuid,\n}\n",
        )
        .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_detects_uuid_pk_through_intervening_attribute() {
    // An attribute (or doc comment) between `#[id]` and the field
    // declaration — e.g. `#[serde(rename = "id")]` — must not be
    // mistaken for the field line itself.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
            models_dir.join("post.rs"),
            "#[autumn_web::model]\npub struct Post {\n    #[id]\n    #[serde(rename = \"id\")]\n    pub id: uuid::Uuid,\n}\n",
        )
        .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_detects_uuid_pk_through_intervening_doc_comment() {
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
            models_dir.join("post.rs"),
            "#[autumn_web::model]\npub struct Post {\n    #[id]\n    /// The primary key.\n    pub id: uuid::Uuid,\n}\n",
        )
        .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_detects_uuid_pk_with_trailing_inline_comment() {
    // `pub id: uuid::Uuid, // primary key` — the trailing comment must
    // not get swept into the extracted type text (which would make it
    // compare unequal to "uuid::Uuid" and miss the UUID PK).
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
            models_dir.join("post.rs"),
            "#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: uuid::Uuid, // primary key\n}\n",
        )
        .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_detects_uuid_pk_with_trailing_block_comment() {
    // `pub id: uuid::Uuid, /* primary key */` — a block comment, not a
    // line comment. The syn-based parser isn't fooled by either.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
            models_dir.join("post.rs"),
            "#[autumn_web::model]\npub struct Post {\n    #[id]\n    pub id: uuid::Uuid, /* primary key */\n}\n",
        )
        .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_detects_uuid_pk_regardless_of_attribute_order() {
    // `#[id]` need not be the first attribute on the field.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(
            models_dir.join("post.rs"),
            "#[autumn_web::model]\npub struct Post {\n    #[serde(rename = \"id\")]\n    #[id]\n    pub id: uuid::Uuid,\n}\n",
        )
        .unwrap();

    let err = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
}

#[test]
fn references_field_handles_unparseable_model_file_gracefully() {
    // A model file that isn't valid Rust (or uses a struct name that
    // doesn't match) must not panic — "can't verify" falls back to no
    // error, same as if the model couldn't be found at all.
    let tmp = project();
    let models_dir = tmp.path().join("src/models");
    fs::create_dir_all(&models_dir).unwrap();
    fs::write(models_dir.join("post.rs"), "this is not valid rust {{{").unwrap();

    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["post:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(plan.warnings.is_empty());
}

// ── self-referential `references` (issue #1026) ───────────────────────────

#[test]
fn self_referential_references_errors_when_own_id_is_uuid() {
    // `Category category:references --id uuid`: the target is the model being created, so it
    // is not on disk yet; the check must use the model's own `--id uuid`.
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Category",
        &["name:String".into(), "category:references".into()],
        "20260427000000",
        &ModelOptions {
            id_type: IdType::Uuid,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("UUID"));
    assert!(err.to_string().contains("self-referential"));
}

#[test]
fn self_referential_references_fine_with_default_bigserial_id() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Category",
        &["name:String".into(), "category:references".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings.is_empty(),
        "a self-reference to the table being created now must not warn \
             'model not found': {:?}",
        plan.warnings
    );
}

#[test]
fn self_referential_references_emits_correct_fk_sql() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Category",
        &["name:String".into(), "category:references".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_categories/up.sql"),
    )
    .unwrap();
    assert!(up.contains("category_id BIGINT NOT NULL REFERENCES categories(id)"));
}
