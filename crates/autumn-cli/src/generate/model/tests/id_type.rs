//! Primary key id types.

use super::*;

// ── IdType (issue #1400) ───────────────────────────────────────────────

#[test]
fn plan_default_id_type_emits_bigserial_and_i64() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ModelOptions::default(),
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("pub id: i64,"),
        "default must emit i64: {model}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("id BIGSERIAL PRIMARY KEY"),
        "default must emit BIGSERIAL: {up}"
    );

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("id -> Int8,"),
        "default schema must emit Int8: {schema}"
    );
}

#[test]
fn plan_uuid_id_type_emits_uuid_type_in_all_outputs() {
    // `--id uuid` threads through model, migration, and schema.
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ModelOptions {
            id_type: IdType::Uuid,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("pub id: uuid::Uuid,"),
        "uuid must emit uuid::Uuid: {model}"
    );
    assert!(
        !model.contains("pub id: i64"),
        "uuid model must not contain i64: {model}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("id UUID PRIMARY KEY DEFAULT gen_random_uuid()"),
        "uuid migration: {up}"
    );
    assert!(
        !up.contains("BIGSERIAL"),
        "uuid migration must not contain BIGSERIAL: {up}"
    );

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("id -> Uuid,"),
        "uuid schema must emit Uuid type: {schema}"
    );
    assert!(
        !schema.contains("id -> Int8"),
        "uuid schema must not contain Int8: {schema}"
    );
}

#[test]
fn plan_uuid_id_migration_has_uuidv7_comment() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Post",
        &[],
        "20260427000000",
        &ModelOptions {
            id_type: IdType::Uuid,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("UUIDv7"),
        "uuid migration must document UUIDv7 upgrade path: {up}"
    );
}

#[test]
fn uuid_dep_always_present_in_model_deps() {
    let uuid_dep = MODEL_DEPS.iter().find(|(k, _)| *k == "uuid");
    assert!(
        uuid_dep.is_some(),
        "MODEL_DEPS must always include the uuid crate (AC5)"
    );
    let (_, spec) = uuid_dep.unwrap();
    assert!(
        spec.contains("serde"),
        "uuid dep must include serde feature"
    );
}

#[test]
fn fk_field_uuid_generates_uuid_column() {
    // A field like `author_id:Uuid` already works via `FieldKind::Uuid`.
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Comment",
        &["author_id:Uuid".into(), "body:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/comment.rs")).unwrap();
    assert!(
        model.contains("pub author_id: uuid::Uuid,"),
        "FK Uuid field: {model}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_comments/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("author_id UUID NOT NULL"),
        "FK Uuid migration: {up}"
    );
}
