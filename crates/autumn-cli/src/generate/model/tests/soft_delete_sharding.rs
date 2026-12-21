//! Soft-delete and sharded models.

use super::*;

// ── Soft-delete model generation (issue #689) ─────────────────

#[test]
fn plan_model_with_soft_delete_emits_deleted_at_migration_column() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ModelOptions {
            soft_delete: true,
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
        up.contains("deleted_at"),
        "soft_delete migration must include deleted_at column: {up}"
    );
    assert!(
        up.contains("NULL"),
        "soft_delete deleted_at must be nullable (no NOT NULL): {up}"
    );
}

#[test]
fn plan_model_with_soft_delete_emits_deleted_at_field_in_struct() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ModelOptions {
            soft_delete: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("deleted_at"),
        "soft_delete model struct must include deleted_at field: {model}"
    );
    assert!(
        model.contains("Option<"),
        "soft_delete deleted_at field must be Option<...>: {model}"
    );
}

#[test]
fn plan_model_without_soft_delete_does_not_emit_deleted_at() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        !model.contains("deleted_at"),
        "model without soft_delete must not contain deleted_at: {model}"
    );
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        !up.contains("deleted_at"),
        "migration without soft_delete must not contain deleted_at: {up}"
    );
}

#[test]
fn plan_model_soft_delete_rejects_explicit_deleted_at_field() {
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "deleted_at:NaiveDateTime".into()],
        "20260427000000",
        &ModelOptions {
            soft_delete: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("deleted_at"),
        "providing deleted_at with soft_delete must error; got: {msg}"
    );
}

#[test]
fn plan_model_soft_delete_schema_includes_deleted_at_column() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
        &ModelOptions {
            soft_delete: true,
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("deleted_at"),
        "schema.rs must include deleted_at column when soft_delete is enabled: {schema}"
    );
}

// ── sharding tests ─────────────────────────────────────────────────────

#[test]
fn model_emits_shard_key_attr() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Account",
        &["tenant_id:i64".into(), "name:String".into()],
        "20260427000000",
        &ModelOptions {
            sharded: true,
            shard_key: Some("tenant_id".into()),
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/account.rs")).unwrap();
    assert!(
        model.contains("#[shard_key = \"tenant_id\"]"),
        "sharded model must emit #[shard_key] attribute: {model}"
    );
}

#[test]
fn model_no_shard_key_attr_when_not_sharded() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        !model.contains("shard_key"),
        "non-sharded model must not emit shard_key: {model}"
    );
}

#[test]
fn migration_notes_shard_target_when_sharded() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Account",
        &["tenant_id:i64".into()],
        "20260427000000",
        &ModelOptions {
            sharded: true,
            shard_key: Some("tenant_id".into()),
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up_sql = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_accounts/up.sql"),
    )
    .unwrap();
    assert!(
        up_sql.contains("autumn migrate --shard"),
        "sharded migration up.sql must note autumn migrate --shard: {up_sql}"
    );
    assert!(
        up_sql.contains("control DB"),
        "sharded migration up.sql must note control DB default: {up_sql}"
    );
}

#[test]
fn migration_no_shard_comment_when_not_sharded() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up_sql = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        !up_sql.contains("autumn migrate --shard"),
        "non-sharded migration must not have shard comment: {up_sql}"
    );
}
