use super::app_wiring::{
    add_jobs_registration_to_app, add_mail_preview_to_app, augment_registered_jobs,
    remove_job_entry, remove_jobs_registration_from_app, remove_mail_preview_from_app,
};
use super::cargo_deps::{
    declares_package, ensure_autumn_web_feature_status,
    ensure_autumn_web_feature_status_in_section, ensure_dev_dependency_test_support,
    ensure_dev_dependency_tokio_test_features,
};
use super::cargo_features::{
    ensure_autumn_web_feature, remove_autumn_web_dev_dependency_feature, remove_autumn_web_feature,
};
use super::columns_sql::{
    MigrationShape, add_columns_down_sql, add_columns_down_sql_for, add_columns_up_sql,
    add_columns_up_sql_for, detect_migration_shape, encrypt_columns_down_sql,
    encrypt_columns_up_sql, remove_columns_down_sql, remove_columns_down_sql_for,
    remove_columns_up_sql, remove_columns_up_sql_for,
};
use super::create_sql::{
    SQLITE_DECIMAL_10_2_REJECTS, create_table_sql_with_metadata_and_id, drop_table_sql,
    position_triggers_down_sql_for, position_triggers_up_sql_for, sqlite_decimal_check,
    unique_index_name, unique_index_sql,
};
use super::main_rs::{
    ensure_mods, ensure_routes_entries, link_models_into_seed_bin, remove_main_mod_declarations,
    remove_routes_entries, remove_routes_entries_with_prefix, unlink_models_from_seed_bin,
    update_main_rs,
};
use super::search::{
    add_search_down_sql_for, add_search_up_sql_for, parse_model_search_config,
    parse_model_search_config_for_table, strip_comments,
};
use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::generate::dsl::parse_field;

fn fields(tokens: &[&str]) -> Vec<Field> {
    tokens.iter().map(|t| parse_field(t).unwrap()).collect()
}

// ── #1384: `{translatable}` storage migration ───────────────────────────

#[test]
fn create_table_gives_a_translatable_column_the_empty_container_default() {
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fields(&["title:String{translatable}", "views:i64"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("title TEXT NOT NULL DEFAULT '{}'"),
        "translatable column needs the empty-container default: {sql}"
    );
    // A plain column on the same table gets no default.
    assert!(sql.contains("views BIGINT NOT NULL"), "{sql}");
    assert!(!sql.contains("views BIGINT NOT NULL DEFAULT"), "{sql}");
}

#[test]
fn schema_block_keeps_a_translatable_column_as_text() {
    let block = schema_table_block_with_id(
        "posts",
        &fields(&["title:String{translatable}"]),
        IdType::BigSerial,
    );
    assert!(block.contains("title -> Text,"), "{block}");
}

#[test]
fn add_column_emits_the_default_and_skips_the_blocking_banner() {
    let sql = add_columns_up_sql("posts", &fields(&["title:String{translatable}"]), "");
    assert!(
        sql.contains("ALTER TABLE posts ADD COLUMN title TEXT NOT NULL DEFAULT '{}'"),
        "{sql}"
    );
    assert!(
        !sql.contains("autumn-safety: potentially-blocking"),
        "a constant default backfills in one statement — no banner: {sql}"
    );
}

#[test]
fn add_column_is_accepted_on_sqlite() {
    // SQLite rejects `ADD COLUMN … NOT NULL` without a DEFAULT; the
    // container default is exactly what makes this portable.
    let sql = add_columns_up_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["title:String{translatable}"]),
        "",
    )
    .expect("SQLite ADD COLUMN accepted for a defaulted column");
    assert!(sql.contains("title TEXT NOT NULL DEFAULT '{}'"), "{sql}");
}

#[test]
fn remove_column_rollback_restores_the_default() {
    let sql = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["title:String{translatable}"]),
        "",
        &[],
    )
    .expect("SQLite rollback accepted for a defaulted column");
    assert!(sql.contains("title TEXT NOT NULL DEFAULT '{}'"), "{sql}");
}

/// AC6: `autumn migrate check` classifies the emitted migration — and
/// classifies it as **safe**. No new unclassified operation type.
#[test]
fn migrate_check_classifies_the_translatable_migration_as_safe() {
    use crate::migrate::safety::{classify_sql, is_safe};

    for sql in [
        create_table_sql_with_metadata_and_id(
            "posts",
            &fields(&["title:String{translatable}"]),
            &BTreeSet::new(),
            &BTreeMap::new(),
            IdType::BigSerial,
        ),
        add_columns_up_sql("posts", &fields(&["title:String{translatable}"]), ""),
    ] {
        let findings = classify_sql(&sql);
        assert!(
            is_safe(&findings),
            "translatable storage must classify as safe, got {findings:?} for:\n{sql}"
        );
    }
}

/// The classification test above is only meaningful if the classifier would
/// actually *say something* about this DDL when the default is missing —
/// otherwise "no findings" would pass for a statement the classifier simply
/// does not understand. Pin the discriminating case: drop the container
/// default and the very same `ADD COLUMN` becomes a recognised
/// `PotentiallyBlocking` finding, not an unclassified one.
#[test]
fn the_container_default_is_what_makes_the_add_column_safe() {
    use crate::migrate::safety::{RiskLevel, classify_sql, is_safe};

    let undefaulted = "ALTER TABLE posts ADD COLUMN title TEXT NOT NULL;";
    let findings = classify_sql(undefaulted);
    assert!(!is_safe(&findings), "control case must not be safe");
    assert!(
        findings
            .iter()
            .any(|f| f.risk == RiskLevel::PotentiallyBlocking
                && f.operation.contains("ADD COLUMN NOT NULL")),
        "the classifier must recognise the shape, not merely stay silent: {findings:?}"
    );
    // And with the default the same statement is classified clean.
    let defaulted = add_columns_up_sql("posts", &fields(&["title:String{translatable}"]), "");
    assert!(is_safe(&classify_sql(&defaulted)));
}

#[test]
fn add_mod_declaration_to_empty() {
    assert_eq!(add_mod_declaration("", "post"), "pub mod post;\n");
}

#[test]
fn add_mod_declaration_idempotent() {
    let initial = "pub mod post;\n";
    assert_eq!(add_mod_declaration(initial, "post"), initial);
}

#[test]
fn add_mod_declaration_appends() {
    let initial = "pub mod user;\n";
    let after = add_mod_declaration(initial, "post");
    assert!(after.contains("pub mod user;"));
    assert!(after.contains("pub mod post;"));
}

#[test]
fn add_mod_recognises_private_mod() {
    let initial = "mod post;\n";
    assert_eq!(add_mod_declaration(initial, "post"), initial);
}

#[test]
fn schema_table_block_minimal() {
    let block = schema_table_block_with_id("posts", &fields(&["title:String"]), IdType::BigSerial);
    assert!(block.contains("posts (id)"));
    assert!(block.contains("id -> Int8,"));
    assert!(block.contains("title -> Text,"));
    assert!(block.contains("created_at -> Timestamp,"));
}

#[test]
fn schema_table_block_nullable() {
    let block = schema_table_block_with_id(
        "posts",
        &fields(&["body:Option<String>"]),
        IdType::BigSerial,
    );
    assert!(block.contains("body -> Nullable<Text>,"));
}

#[test]
fn append_schema_table_idempotent() {
    let f = fields(&["title:String"]);
    let first = append_schema_table("", "posts", &f);
    let second = append_schema_table(&first, "posts", &f);
    assert_eq!(first, second);
}

#[test]
fn append_schema_table_to_existing_keeps_old() {
    let f1 = fields(&["title:String"]);
    let f2 = fields(&["name:String"]);
    let first = append_schema_table("", "posts", &f1);
    let combined = append_schema_table(&first, "users", &f2);
    assert!(combined.contains("posts (id)"));
    assert!(combined.contains("users (id)"));
}

#[test]
fn create_table_sql_minimal() {
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fields(&["title:String"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(sql.contains("CREATE TABLE posts ("));
    assert!(sql.contains("id BIGSERIAL PRIMARY KEY"));
    assert!(sql.contains("title TEXT NOT NULL"));
    assert!(sql.contains("created_at TIMESTAMP NOT NULL DEFAULT NOW()"));
}

#[test]
fn create_table_sql_no_extra_fields() {
    let sql = create_table_sql_with_metadata_and_id(
        "widgets",
        &[],
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(sql.contains("id BIGSERIAL PRIMARY KEY"));
    assert!(sql.contains("created_at"));
}

#[test]
fn create_table_sql_nullable() {
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fields(&["body:Option<Text>"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(sql.contains("body TEXT NULL"));
}

#[test]
fn drop_table_sql_simple() {
    assert_eq!(drop_table_sql("posts"), "DROP TABLE posts;\n");
}

// ── references field: FK column + constraint + index (issue #1026) ─────

#[test]
fn create_table_sql_emits_fk_column_with_constraint() {
    let sql = create_table_sql_with_metadata_and_id(
        "comments",
        &fields(&["body:Text", "post:references"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("post_id BIGINT NOT NULL REFERENCES posts(id)"),
        "expected FK column with constraint; got:\n{sql}"
    );
}

#[test]
fn create_table_sql_emits_fk_index_automatically() {
    let sql = create_table_sql_with_metadata_and_id(
        "comments",
        &fields(&["post:references"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("CREATE INDEX idx_comments_post_id ON comments (post_id);"),
        "expected an automatic FK index; got:\n{sql}"
    );
}

#[test]
fn create_table_sql_nullable_reference_has_no_not_null_but_keeps_constraint_and_index() {
    let sql = create_table_sql_with_metadata_and_id(
        "comments",
        &fields(&["post:references?"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("post_id BIGINT NULL REFERENCES posts(id)"),
        "nullable FK column must omit NOT NULL but keep the constraint; got:\n{sql}"
    );
    assert!(sql.contains("CREATE INDEX idx_comments_post_id ON comments (post_id);"));
}

#[test]
fn create_table_sql_fk_index_not_duplicated_when_also_passed_via_index_flag() {
    let mut explicit_indexes = BTreeSet::new();
    explicit_indexes.insert("post_id".to_owned());
    let sql = create_table_sql_with_metadata_and_id(
        "comments",
        &fields(&["post:references"]),
        &explicit_indexes,
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert_eq!(
        sql.matches("CREATE INDEX idx_comments_post_id").count(),
        1,
        "the FK index and an explicit --index on the same field must not \
             produce two CREATE INDEX statements:\n{sql}"
    );
}

// ── position field: NOT NULL BIGINT column + auto index (issue #1358) ──

#[test]
fn create_table_sql_emits_position_column_not_null_bigint() {
    let sql = create_table_sql_with_metadata_and_id(
        "tasks",
        &fields(&["title:String", "rank:position"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("rank BIGINT NOT NULL"),
        "expected a NOT NULL BIGINT position column; got:\n{sql}"
    );
}

#[test]
fn create_table_sql_unscoped_position_gets_single_column_index() {
    let sql = create_table_sql_with_metadata_and_id(
        "tasks",
        &fields(&["rank:position"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("CREATE INDEX idx_tasks_rank ON tasks (rank);"),
        "expected a plain index on the unscoped position column; got:\n{sql}"
    );
}

#[test]
fn create_table_sql_scoped_position_gets_composite_index() {
    let sql = create_table_sql_with_metadata_and_id(
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("CREATE INDEX idx_tasks_board_id_rank ON tasks (board_id, rank);"),
        "expected a composite (scope, position) index; got:\n{sql}"
    );
    // The composite index replaces a plain single-column one — no
    // redundant `CREATE INDEX ... (rank)` on top of it.
    assert!(
        !sql.contains("CREATE INDEX idx_tasks_rank ON tasks (rank);"),
        "must not also emit a redundant plain index on the position column alone:\n{sql}"
    );
}

#[test]
fn create_table_sql_position_scope_reference_still_gets_its_own_fk_index() {
    // The scope column is a `references` field, so it keeps its own FK index (#1026) alongside
    // the composite (scope, position) index: one serves FK joins, the other ordered scans
    // within a scope.
    let sql = create_table_sql_with_metadata_and_id(
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("CREATE INDEX idx_tasks_board_id ON tasks (board_id);"),
        "expected the scope column's own FK index to survive; got:\n{sql}"
    );
}

// ── position triggers: insert-assign + delete-compact (issue #1358) ────

#[test]
fn position_triggers_empty_when_no_position_field() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["title:String"]),
    );
    assert_eq!(up, "");
    let down = position_triggers_down_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["title:String"]),
    );
    assert_eq!(down, "");
}

#[test]
fn position_triggers_postgres_unscoped_assign_and_compact() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position"]),
    );
    assert!(
        up.contains("CREATE FUNCTION tasks_rank_assign() RETURNS TRIGGER"),
        "got:\n{up}"
    );
    assert!(
        up.contains(
            "NEW.\"rank\" := COALESCE((SELECT MAX(\"rank\") + 1 FROM \"tasks\" WHERE TRUE), 0);"
        ),
        "got:\n{up}"
    );
    assert!(
        up.contains("BEFORE INSERT ON \"tasks\""),
        "insert assignment must run BEFORE INSERT on Postgres so it mutates NEW directly: {up}"
    );
    assert!(
        up.contains("CREATE FUNCTION tasks_rank_compact() RETURNS TRIGGER"),
        "got:\n{up}"
    );
    assert!(
        up.contains("FROM \"tasks\" WHERE TRUE AND \"rank\" >= autumn_gap.first"),
        "got:\n{up}"
    );
    assert!(
        up.contains(
            "AFTER DELETE ON \"tasks\" REFERENCING OLD TABLE AS autumn_removed FOR EACH STATEMENT"
        ),
        "one statement can remove several rows, so compaction runs per statement (#4300): {up}"
    );
    assert!(
        !up.contains("compact_soft"),
        "no deleted_at column, so no soft-delete trigger: {up}"
    );
}

#[test]
fn position_triggers_postgres_assign_and_compact_share_an_advisory_lock() {
    // Insert's `SELECT MAX(position)` is a plain read and can miss a concurrent delete's
    // compaction shift, leaving a gap. Both triggers take the same `pg_advisory_xact_lock` key
    // so insert and delete-compaction on one scope serialize.
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position"]),
    );
    let assign_fn = up
        .split("CREATE FUNCTION tasks_rank_assign()")
        .nth(1)
        .expect("assign function body");
    let assign_fn = &assign_fn[..assign_fn.find("$$ LANGUAGE").unwrap_or(assign_fn.len())];
    assert!(
        assign_fn.contains("pg_advisory_xact_lock(hashtext('tasks_rank_assign'), 0)"),
        "the insert-assign trigger must take the advisory lock before reading MAX: {assign_fn}"
    );
    let advisory_pos = assign_fn.find("pg_advisory_xact_lock").unwrap();
    let select_max_pos = assign_fn.find("SELECT MAX").unwrap();
    assert!(
        advisory_pos < select_max_pos,
        "the lock must be acquired BEFORE the MAX(position) read, or a concurrent \
             insert can still race in between: {assign_fn}"
    );

    let compact_fn = up
        .split("CREATE FUNCTION tasks_rank_compact()")
        .nth(1)
        .expect("compact function body");
    let compact_fn = &compact_fn[..compact_fn.find("$$ LANGUAGE").unwrap_or(compact_fn.len())];
    assert!(
        compact_fn.contains("pg_advisory_xact_lock(hashtext('tasks_rank_assign'), 0)"),
        "the delete-compact trigger must take the SAME lock key as the assign \
             trigger: {compact_fn}"
    );
    let advisory_pos = compact_fn.find("pg_advisory_xact_lock").unwrap();
    let update_pos = compact_fn.find("UPDATE \"tasks\"").unwrap();
    assert!(
        advisory_pos < update_pos,
        "the lock must be acquired BEFORE the compaction UPDATE: {compact_fn}"
    );
}

#[test]
fn position_triggers_postgres_soft_delete_compact_also_takes_the_advisory_lock() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position", "deleted_at:Option<NaiveDateTime>"]),
    );
    let compact_soft_fn = up
        .split("CREATE FUNCTION tasks_rank_compact_soft()")
        .nth(1)
        .expect("compact_soft function body");
    assert!(
        compact_soft_fn.contains("pg_advisory_xact_lock(hashtext('tasks_rank_assign'), 0)"),
        "the soft-delete compaction trigger must take the same advisory lock too: \
             {compact_soft_fn}"
    );
}

#[test]
fn position_triggers_postgres_scoped_advisory_lock_keys_on_scope_value() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
    );
    assert!(
        up.contains(
            "pg_advisory_xact_lock(hashtext('tasks_rank_assign'), hashtext(NEW.\"board_id\"::text))"
        ),
        "the assign trigger's lock must be scoped to board_id, not a table-wide \
             constant, so unrelated boards never contend: {up}"
    );
    assert!(
        up.contains(
            "pg_advisory_xact_lock(hashtext('tasks_rank_assign'), hashtext(autumn_gap.list::text))"
        ) && up.contains("SELECT \"board_id\" AS list, MIN(\"rank\") AS first FROM autumn_removed"),
        "the compact trigger's lock must use the same scope key, from the removed rows: {up}"
    );
}

#[test]
fn position_triggers_postgres_scoped_uses_scope_column() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
    );
    assert!(
        up.contains("WHERE \"board_id\" = NEW.\"board_id\""),
        "got:\n{up}"
    );
    assert!(
        up.contains("\"board_id\" = autumn_gap.list AND \"rank\" >= autumn_gap.first"),
        "got:\n{up}"
    );
}

#[test]
fn position_triggers_postgres_scoped_adds_rescope_trigger() {
    // An UPDATE that reassigns the scope FK (moving a card to another board) must close the gap
    // in the old scope and append the row to the new one, or positions stop being contiguous
    // (#1358).
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
    );
    assert!(
        up.contains("CREATE FUNCTION tasks_rank_rescope() RETURNS TRIGGER"),
        "got:\n{up}"
    );
    assert!(
        up.contains(
            "CREATE TRIGGER tasks_rank_rescope_trg BEFORE UPDATE OF \"board_id\" ON \"tasks\""
        ),
        "must be BEFORE UPDATE so it can mutate NEW.rank directly: {up}"
    );
    assert!(
        up.contains("WHEN (NEW.\"board_id\" IS DISTINCT FROM OLD.\"board_id\")"),
        "must only fire when the scope actually changes: {up}"
    );
    let rescope_fn = up
        .split("CREATE FUNCTION tasks_rank_rescope()")
        .nth(1)
        .expect("rescope function body");
    let rescope_fn = &rescope_fn[..rescope_fn.find("$$ LANGUAGE").unwrap_or(rescope_fn.len())];
    assert!(
            rescope_fn.contains(
                "UPDATE \"tasks\" SET \"rank\" = \"rank\" - 1 WHERE \"board_id\" = OLD.\"board_id\" AND \"rank\" > OLD.\"rank\";"
            ),
            "must compact the old scope: {rescope_fn}"
        );
    assert!(
            rescope_fn.contains(
                "NEW.\"rank\" := COALESCE((SELECT MAX(\"rank\") + 1 FROM \"tasks\" WHERE \"board_id\" = NEW.\"board_id\"), 0);"
            ),
            "must append to the end of the new scope: {rescope_fn}"
        );
    // Both scope keys are locked in hash-ascending order (as move_to locks rows id-ascending),
    // so two rows swapping scopes concurrently cannot deadlock.
    assert!(
        rescope_fn.contains("hashtext(OLD.\"board_id\"::text) <= hashtext(NEW.\"board_id\"::text)"),
        "must lock old/new scope keys in a fixed order: {rescope_fn}"
    );
    assert!(
        rescope_fn.contains(
            "pg_advisory_xact_lock(hashtext('tasks_rank_assign'), hashtext(OLD.\"board_id\"::text))"
        ) && rescope_fn.contains(
            "pg_advisory_xact_lock(hashtext('tasks_rank_assign'), hashtext(NEW.\"board_id\"::text))"
        ),
        "must lock BOTH the old and new scope's advisory key, same key as \
             assign/compact so they fully serialize: {rescope_fn}"
    );
}

#[test]
fn position_triggers_postgres_unscoped_position_has_no_rescope_trigger() {
    // No scope column exists to reassign on an unscoped position field.
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position"]),
    );
    assert!(
        !up.contains("rescope"),
        "an unscoped position field must not emit a rescope trigger: {up}"
    );
}

#[test]
fn position_triggers_postgres_rescope_skips_soft_deleted_rows() {
    // A soft-deleted row is outside both scopes' live sequences; compact_soft/restore own that
    // transition, not rescope.
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&[
            "board:references",
            "rank:position{scope:board_id}",
            "deleted_at:Option<NaiveDateTime>",
        ]),
    );
    assert!(
            up.contains(
                "WHEN (NEW.\"board_id\" IS DISTINCT FROM OLD.\"board_id\" AND OLD.deleted_at IS NULL AND NEW.deleted_at IS NULL)"
            ),
            "got:\n{up}"
        );
}

#[test]
fn position_triggers_postgres_soft_delete_adds_compaction_trigger() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position", "deleted_at:Option<NaiveDateTime>"]),
    );
    assert!(
        up.contains("CREATE FUNCTION tasks_rank_compact_soft() RETURNS TRIGGER"),
        "got:\n{up}"
    );
    assert!(
        up.contains("OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL"),
        "got:\n{up}"
    );
    assert!(
        up.contains("AFTER UPDATE OF deleted_at ON \"tasks\""),
        "an edit of another column must not run it: {up}"
    );
    assert!(
        up.contains("FROM autumn_removed WHERE deleted_at IS NULL"),
        "a purge of an already deleted row must not shift the live rows: {up}"
    );
}

#[test]
fn position_triggers_postgres_soft_delete_adds_restore_trigger() {
    // compact_soft only handles deletion. Without a restore trigger, a restored row re-enters
    // the live set with its stale position, which another row may now hold (#1358).
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position", "deleted_at:Option<NaiveDateTime>"]),
    );
    assert!(
        up.contains("CREATE FUNCTION tasks_rank_restore() RETURNS TRIGGER"),
        "got:\n{up}"
    );
    assert!(
        up.contains(
            "CREATE TRIGGER tasks_rank_restore_trg BEFORE UPDATE OF deleted_at ON \"tasks\""
        ),
        "must be BEFORE UPDATE so it can mutate NEW.rank directly: {up}"
    );
    assert!(
        up.contains("WHEN (OLD.deleted_at IS NOT NULL AND NEW.deleted_at IS NULL)"),
        "must only fire on the restore direction (compact_soft owns the other): {up}"
    );
    let restore_fn = up
        .split("CREATE FUNCTION tasks_rank_restore()")
        .nth(1)
        .expect("restore function body");
    let restore_fn = &restore_fn[..restore_fn.find("$$ LANGUAGE").unwrap_or(restore_fn.len())];
    assert!(
        restore_fn.contains("pg_advisory_xact_lock(hashtext('tasks_rank_assign'), 0)"),
        "must take the same advisory lock as assign/compact: {restore_fn}"
    );
    assert!(
            restore_fn.contains(
                "NEW.\"rank\" := COALESCE((SELECT MAX(\"rank\") + 1 FROM \"tasks\" WHERE TRUE AND deleted_at IS NULL), 0);"
            ),
            "must append the restored row to the end of the live sequence: {restore_fn}"
        );
}

#[test]
fn position_triggers_postgres_down_drops_functions_with_cascade() {
    let down = position_triggers_down_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position", "deleted_at:Option<NaiveDateTime>"]),
    );
    assert!(
        down.contains("DROP FUNCTION IF EXISTS tasks_rank_assign() CASCADE;"),
        "got:\n{down}"
    );
    assert!(
        down.contains("DROP FUNCTION IF EXISTS tasks_rank_compact() CASCADE;"),
        "got:\n{down}"
    );
    assert!(
        down.contains("DROP FUNCTION IF EXISTS tasks_rank_compact_soft() CASCADE;"),
        "got:\n{down}"
    );
    assert!(
        down.contains("DROP FUNCTION IF EXISTS tasks_rank_restore() CASCADE;"),
        "got:\n{down}"
    );
    assert!(
        !down.contains("rescope"),
        "unscoped position field must not emit a rescope function to drop: {down}"
    );
}

#[test]
fn position_triggers_postgres_down_drops_rescope_function_when_scoped() {
    let down = position_triggers_down_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
    );
    assert!(
        down.contains("DROP FUNCTION IF EXISTS tasks_rank_rescope() CASCADE;"),
        "got:\n{down}"
    );
}

// ── prior-index-aware Remove…From… on SQLite (#1906) ───────────────────

fn prior(create: &str, table: &str) -> Vec<crate::generate::prior_index::PriorIndex> {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("2026_01_01_000000_a");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("up.sql"),
        format!(
            "CREATE TABLE {table} (id INTEGER PRIMARY KEY, author_id INTEGER, \
                 title TEXT, body TEXT, slug TEXT);\n{create}"
        ),
    )
    .unwrap();
    crate::generate::prior_index::scan_prior_indexes(
        tmp.path(),
        table,
        &["author_id", "title", "body", "slug"],
    )
    .unwrap()
}

#[test]
fn sqlite_remove_column_drops_a_prior_composite_index_first() {
    let indexes = prior(
        "CREATE INDEX idx_posts_author_title ON posts (author_id, title);",
        "posts",
    );
    let up = remove_columns_up_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["title:String"]),
        "",
        &indexes,
    );
    let drop_index = up
        .find("DROP INDEX IF EXISTS idx_posts_author_title;")
        .unwrap_or_else(|| panic!("composite index must be dropped:\n{up}"));
    let drop_column = up
        .find("ALTER TABLE posts DROP COLUMN title;")
        .unwrap_or_else(|| panic!("column must be dropped:\n{up}"));
    assert!(
        drop_index < drop_column,
        "index drop must come first:\n{up}"
    );
}

#[test]
fn sqlite_remove_column_restores_a_prior_index_on_rollback() {
    let indexes = prior(
        "CREATE INDEX idx_posts_author_title ON posts (author_id, title);",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["title:Option<String>"]),
        "",
        &indexes,
    )
    .unwrap();
    let add = down
        .find("ALTER TABLE posts ADD COLUMN title")
        .unwrap_or_else(|| panic!("column must be re-added:\n{down}"));
    let recreate = down
        .find("CREATE INDEX idx_posts_author_title ON posts (author_id, title);")
        .unwrap_or_else(|| panic!("index must be re-created:\n{down}"));
    assert!(
        add < recreate,
        "column must exist before the index:\n{down}"
    );
}

#[test]
fn sqlite_remove_column_ignores_a_prior_index_on_other_columns() {
    let indexes = prior("CREATE INDEX idx_posts_body ON posts (body);", "posts");
    let up = remove_columns_up_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["title:String"]),
        "",
        &indexes,
    );
    assert!(!up.contains("idx_posts_body"), "got:\n{up}");
}

#[test]
fn sqlite_remove_column_does_not_repeat_the_conventional_index_name() {
    // The generator already emits `idx_<table>_<col>` unconditionally; a
    // scanned index of the same name must not produce a duplicate DROP.
    let indexes = prior("CREATE INDEX idx_posts_title ON posts (title);", "posts");
    let up = remove_columns_up_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["title:String"]),
        "",
        &indexes,
    );
    assert_eq!(
        up.matches("DROP INDEX IF EXISTS idx_posts_title;").count(),
        1,
        "got:\n{up}"
    );
}

#[test]
fn postgres_remove_column_ignores_prior_indexes() {
    // Postgres cascades index drops with the column; its output must stay
    // byte-for-byte identical to the prior-index-unaware path.
    let indexes = prior(
        "CREATE INDEX idx_posts_author_title ON posts (author_id, title);",
        "posts",
    );
    let with = remove_columns_up_sql_for(
        DatabaseBackend::Postgres,
        "posts",
        &fields(&["title:String"]),
        "",
        &indexes,
    );
    let without = remove_columns_up_sql_for(
        DatabaseBackend::Postgres,
        "posts",
        &fields(&["title:String"]),
        "",
        &[],
    );
    assert_eq!(with, without);
}

#[test]
fn sqlite_remove_column_never_recreates_one_index_twice() {
    // The per-field loop already re-creates a `unique` field's index by the
    // same name the scan recovers. Emitting both fails the whole rollback
    // with "index idx_posts_slug_unique already exists".
    let indexes = prior(
        "CREATE UNIQUE INDEX idx_posts_slug_unique ON posts (slug);",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["slug:Option<String>:unique"]),
        "",
        &indexes,
    )
    .unwrap();
    assert_eq!(
        down.matches("idx_posts_slug_unique ON posts (slug);")
            .count(),
        1,
        "got:\n{down}"
    );
}

#[test]
fn sqlite_remove_reference_column_never_recreates_its_auto_index_twice() {
    let indexes = prior(
        "CREATE INDEX idx_posts_author_id ON posts (author_id);",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["author:references?"]),
        "",
        &indexes,
    )
    .unwrap();
    assert_eq!(
        down.matches("idx_posts_author_id ON posts (author_id);")
            .count(),
        1,
        "got:\n{down}"
    );
}

#[test]
fn sqlite_rollback_keeps_a_prior_unique_index_on_a_conventional_name() {
    // The scanned UNIQUE index wins over the regenerated plain one (#2580).
    let indexes = prior(
        "CREATE UNIQUE INDEX idx_posts_author_id ON posts (author_id);",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["author:references?"]),
        "",
        &indexes,
    )
    .unwrap();
    assert!(
        down.contains("CREATE UNIQUE INDEX idx_posts_author_id ON posts (author_id);"),
        "got:\n{down}"
    );
    assert_eq!(
        down.matches("idx_posts_author_id ON").count(),
        1,
        "got:\n{down}"
    );
    let add = down.find("ADD COLUMN author_id").expect("column re-added");
    assert!(
        add < down.find("CREATE UNIQUE INDEX").unwrap(),
        "got:\n{down}"
    );
}

#[test]
fn sqlite_rollback_prior_index_name_match_ignores_case_and_quotes() {
    let indexes = prior(
        "CREATE UNIQUE INDEX \"IDX_posts_author_id\" ON posts (author_id);",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["author:references?"]),
        "",
        &indexes,
    )
    .unwrap();
    assert!(down.contains("CREATE UNIQUE INDEX"), "got:\n{down}");
    assert!(
        !down.contains("CREATE INDEX idx_posts_author_id"),
        "got:\n{down}"
    );
}

#[test]
fn sqlite_rollback_keeps_both_indexes_when_names_differ() {
    let indexes = prior(
        "CREATE UNIQUE INDEX idx_posts_author ON posts (author_id);",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["author:references?"]),
        "",
        &indexes,
    )
    .unwrap();
    assert!(
        down.contains("CREATE INDEX idx_posts_author_id ON"),
        "got:\n{down}"
    );
    assert!(
        down.contains("CREATE UNIQUE INDEX idx_posts_author ON"),
        "got:\n{down}"
    );
}

#[test]
fn sqlite_rollback_prior_index_replaces_a_unique_field_index() {
    let indexes = prior(
        "CREATE UNIQUE INDEX idx_posts_slug_unique ON posts (slug) WHERE slug IS NOT NULL;",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        &fields(&["slug:Option<String>:unique"]),
        "",
        &indexes,
    )
    .unwrap();
    assert_eq!(
        down.matches("idx_posts_slug_unique ON").count(),
        1,
        "got:\n{down}"
    );
    assert!(down.contains("WHERE slug IS NOT NULL"), "got:\n{down}");
}

#[test]
fn postgres_rollback_still_regenerates_the_plain_index() {
    let indexes = prior(
        "CREATE UNIQUE INDEX idx_posts_author_id ON posts (author_id);",
        "posts",
    );
    let down = remove_columns_down_sql_for(
        DatabaseBackend::Postgres,
        "posts",
        &fields(&["author:references?"]),
        "",
        &indexes,
    )
    .unwrap();
    assert!(
        down.contains("CREATE INDEX idx_posts_author_id ON posts (author_id);"),
        "got:\n{down}"
    );
}

#[test]
fn sqlite_remove_two_columns_sharing_one_composite_index_recreates_it_once() {
    let indexes = prior(
        "CREATE INDEX idx_posts_author_title ON posts (author_id, title);",
        "posts",
    );
    let f = fields(&["title:Option<String>", "author_id:Option<i64>"]);
    let up = remove_columns_up_sql_for(DatabaseBackend::Sqlite, "posts", &f, "", &indexes);
    let down =
        remove_columns_down_sql_for(DatabaseBackend::Sqlite, "posts", &f, "", &indexes).unwrap();
    // The up path drops it once, ahead of the first DROP COLUMN, not once per column.
    assert_eq!(
        up.matches("DROP INDEX IF EXISTS idx_posts_author_title;")
            .count(),
        1,
        "got:\n{up}"
    );
    // And the rollback creates it exactly once.
    assert_eq!(
        down.matches("CREATE INDEX idx_posts_author_title").count(),
        1,
        "got:\n{down}"
    );
}

#[test]
fn position_triggers_sqlite_unscoped_assign_and_compact() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Sqlite,
        "tasks",
        &fields(&["rank:position"]),
    );
    assert!(
        up.contains("CREATE TRIGGER \"tasks_rank_assign\" AFTER INSERT ON \"tasks\""),
        "got:\n{up}"
    );
    assert!(
            up.contains(
                "UPDATE \"tasks\" SET \"rank\" = (SELECT COALESCE(MAX(\"rank\"), -1) + 1 FROM \"tasks\" WHERE 1=1 AND id != new.id) WHERE id = new.id;"
            ),
            "got:\n{up}"
        );
    assert!(
        up.contains("CREATE TRIGGER \"tasks_rank_compact\" AFTER DELETE ON \"tasks\""),
        "got:\n{up}"
    );
    assert!(
        up.contains(
            "UPDATE \"tasks\" SET \"rank\" = \"rank\" - 1 WHERE 1=1 AND \"rank\" > old.\"rank\";"
        ),
        "got:\n{up}"
    );
}

#[test]
fn position_triggers_sqlite_scoped_uses_scope_column() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Sqlite,
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
    );
    assert!(
        up.contains("WHERE \"board_id\" = new.\"board_id\" AND id != new.id"),
        "got:\n{up}"
    );
    assert!(
        up.contains("WHERE \"board_id\" = old.\"board_id\" AND \"rank\" > old.\"rank\";"),
        "got:\n{up}"
    );
}

#[test]
fn position_triggers_sqlite_scoped_adds_rescope_trigger() {
    // `SQLite` can't mutate NEW in a BEFORE trigger, so this must be
    // AFTER UPDATE with a follow-up corrective UPDATE, mirroring the
    // `_assign` trigger's own AFTER-INSERT correction.
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Sqlite,
        "tasks",
        &fields(&["board:references", "rank:position{scope:board_id}"]),
    );
    assert!(
        up.contains(
            "CREATE TRIGGER \"tasks_rank_rescope\" AFTER UPDATE OF \"board_id\" ON \"tasks\""
        ),
        "got:\n{up}"
    );
    assert!(
        up.contains("WHEN old.\"board_id\" IS NOT new.\"board_id\""),
        "got:\n{up}"
    );
    assert!(
            up.contains(
                "UPDATE \"tasks\" SET \"rank\" = \"rank\" - 1 WHERE \"board_id\" = old.\"board_id\" AND \"rank\" > old.\"rank\";"
            ),
            "must compact the old scope: {up}"
        );
    assert!(
            up.contains(
                "UPDATE \"tasks\" SET \"rank\" = (SELECT COALESCE(MAX(\"rank\"), -1) + 1 FROM \"tasks\" WHERE \"board_id\" = new.\"board_id\" AND id != new.id) WHERE id = new.id;"
            ),
            "must append to the end of the new scope: {up}"
        );
}

#[test]
fn position_triggers_sqlite_rescope_skips_soft_deleted_rows() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Sqlite,
        "tasks",
        &fields(&[
            "board:references",
            "rank:position{scope:board_id}",
            "deleted_at:Option<NaiveDateTime>",
        ]),
    );
    assert!(
            up.contains(
                "WHEN old.\"board_id\" IS NOT new.\"board_id\" AND old.deleted_at IS NULL AND new.deleted_at IS NULL"
            ),
            "got:\n{up}"
        );
}

#[test]
fn position_triggers_sqlite_soft_delete_adds_compaction_trigger() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Sqlite,
        "tasks",
        &fields(&["rank:position", "deleted_at:Option<NaiveDateTime>"]),
    );
    assert!(
        up.contains(
            "CREATE TRIGGER \"tasks_rank_compact_soft\" AFTER UPDATE OF deleted_at ON \"tasks\""
        ),
        "got:\n{up}"
    );
    assert!(
        up.contains("WHEN old.deleted_at IS NULL AND new.deleted_at IS NOT NULL"),
        "got:\n{up}"
    );
}

#[test]
fn position_triggers_sqlite_soft_delete_adds_restore_trigger() {
    let up = position_triggers_up_sql_for(
        DatabaseBackend::Sqlite,
        "tasks",
        &fields(&["rank:position", "deleted_at:Option<NaiveDateTime>"]),
    );
    assert!(
        up.contains(
            "CREATE TRIGGER \"tasks_rank_restore\" AFTER UPDATE OF deleted_at ON \"tasks\""
        ),
        "got:\n{up}"
    );
    assert!(
        up.contains("WHEN old.deleted_at IS NOT NULL AND new.deleted_at IS NULL"),
        "got:\n{up}"
    );
    assert!(
            up.contains(
                "UPDATE \"tasks\" SET \"rank\" = (SELECT COALESCE(MAX(\"rank\"), -1) + 1 FROM \"tasks\" WHERE 1=1 AND deleted_at IS NULL AND id != new.id) WHERE id = new.id;"
            ),
            "must append the restored row to the end of the live sequence: {up}"
        );
}

#[test]
fn position_triggers_sqlite_down_is_a_noop() {
    // SQLite triggers are dropped automatically with their table.
    let down = position_triggers_down_sql_for(
        DatabaseBackend::Sqlite,
        "tasks",
        &fields(&["rank:position"]),
    );
    assert_eq!(down, "");
}

#[test]
fn add_columns_up_sql_rejects_position_field() {
    let err = add_columns_up_sql_for(
        DatabaseBackend::Postgres,
        "tasks",
        &fields(&["rank:position"]),
        "",
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("position"), "unexpected error: {msg}");
}

// ── unique field marker: CREATE UNIQUE INDEX (issue #1032) ──────────────

#[test]
fn create_table_sql_emits_unique_index_for_dsl_marker() {
    let sql = create_table_sql_with_metadata_and_id(
        "users",
        &fields(&["email:String:unique"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_users_email_unique ON users (email);"),
        "expected a unique index for the `:unique`-marked field; got:\n{sql}"
    );
}

#[test]
fn create_table_sql_unique_index_is_distinct_from_plain_index() {
    // A `--index`-flagged field emits `idx_<table>_<field>` (no `_unique`
    // suffix); a `unique`-marked field must use a distinct name so the
    // two kinds of index never collide even on the same column.
    let sql = create_table_sql_with_metadata_and_id(
        "users",
        &fields(&["email:String:unique"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        !sql.contains("CREATE INDEX idx_users_email ON users (email);"),
        "a unique field must not also emit a plain, non-unique index; got:\n{sql}"
    );
}

#[test]
fn create_table_sql_unique_field_not_duplicated_when_also_passed_via_index_flag() {
    let mut explicit_indexes = BTreeSet::new();
    explicit_indexes.insert("email".to_owned());
    let sql = create_table_sql_with_metadata_and_id(
        "users",
        &fields(&["email:String:unique"]),
        &explicit_indexes,
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert_eq!(
        sql.matches("CREATE UNIQUE INDEX idx_users_email_unique")
            .count(),
        1,
        "got:\n{sql}"
    );
    assert!(
        !sql.contains("CREATE INDEX idx_users_email ON"),
        "the unique index already covers lookups; a redundant plain index \
             must not also be emitted:\n{sql}"
    );
}

#[test]
fn create_table_sql_unique_nullable_field_keeps_null_and_unique_index() {
    let sql = create_table_sql_with_metadata_and_id(
        "users",
        &fields(&["nickname:Option<String>:unique"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(sql.contains("nickname TEXT NULL"), "got:\n{sql}");
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_users_nickname_unique ON users (nickname);"),
        "got:\n{sql}"
    );
}

#[test]
fn add_columns_up_sql_emits_unique_index() {
    let sql = add_columns_up_sql("users", &fields(&["email:String:unique"]), "");
    assert!(
        sql.contains("ALTER TABLE users ADD COLUMN email TEXT NOT NULL;"),
        "got:\n{sql}"
    );
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_users_email_unique ON users (email);"),
        "got:\n{sql}"
    );
}

#[test]
fn remove_columns_down_sql_restores_unique_index_for_unique_field() {
    let sql = remove_columns_down_sql("users", &fields(&["email:String:unique"]), "");
    assert!(
        sql.contains("ALTER TABLE users ADD COLUMN email TEXT NOT NULL"),
        "got:\n{sql}"
    );
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_users_email_unique ON users (email);"),
        "rollback of RemoveXFromY must restore the UNIQUE index, not just the \
             bare column; got:\n{sql}"
    );
}

#[test]
fn add_columns_up_sql_unique_reference_skips_redundant_plain_index() {
    // A field that is both `references` and `unique` gets only the unique index; a plain index
    // on the same column would be redundant. `create_table_sql_with_metadata_and_id` dedupes
    // the same way (#1032).
    let sql = add_columns_up_sql("posts", &fields(&["author:references:unique"]), "");
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_posts_author_id_unique ON posts (author_id);"),
        "got:\n{sql}"
    );
    assert!(
        !sql.contains("CREATE INDEX idx_posts_author_id ON posts (author_id);"),
        "a references field that is also unique must not get a redundant \
             plain index alongside its unique index; got:\n{sql}"
    );
}

#[test]
fn remove_columns_down_sql_unique_reference_skips_redundant_plain_index() {
    // The rollback restores the shape `AddXToY` creates, without the redundant plain index.
    let sql = remove_columns_down_sql("posts", &fields(&["author:references:unique"]), "");
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_posts_author_id_unique ON posts (author_id);"),
        "got:\n{sql}"
    );
    assert!(
        !sql.contains("CREATE INDEX idx_posts_author_id ON posts (author_id);"),
        "got:\n{sql}"
    );
}

#[test]
fn unique_index_sql_names_index_with_unique_suffix() {
    assert_eq!(
        unique_index_sql("users", "email", &[]),
        "CREATE UNIQUE INDEX idx_users_email_unique ON users (email);\n"
    );
}

#[test]
fn unique_index_name_short_names_pass_through_unchanged() {
    assert_eq!(
        unique_index_name("users", "email", &[]),
        "idx_users_email_unique"
    );
}

#[test]
fn unique_index_name_truncates_long_names_to_fit_postgres_limit() {
    let table = "a_very_long_table_name_that_pushes_the_identifier_over_the_limit";
    let field = "an_equally_long_field_name_for_good_measure";
    let name = unique_index_name(table, field, &[]);
    assert!(
        name.len() <= 63,
        "index name must fit Postgres's identifier limit, got {} bytes: {name}",
        name.len()
    );
    assert!(
        name.starts_with("idx_a_very_long_table_name"),
        "got: {name}"
    );
}

#[test]
fn unique_index_name_disambiguates_distinct_long_names_that_share_a_prefix() {
    // Two (table, field) pairs that truncate to the same prefix still get distinct names, or
    // the runtime `unique_violation_field` match would blame the wrong field (#1032).
    let table = "a_very_long_table_name_that_pushes_the_identifier_over_the_limit";
    let name_a = unique_index_name(table, "an_equally_long_field_name_alpha_variant", &[]);
    let name_b = unique_index_name(table, "an_equally_long_field_name_bravo_variant", &[]);
    assert_ne!(name_a, name_b);
}

#[test]
fn unique_index_name_is_deterministic() {
    let table = "a_very_long_table_name_that_pushes_the_identifier_over_the_limit";
    let field = "an_equally_long_field_name_for_good_measure";
    assert_eq!(
        unique_index_name(table, field, &[]),
        unique_index_name(table, field, &[])
    );
}

#[test]
fn unique_index_sql_uses_truncated_name_for_long_identifiers() {
    let table = "a_very_long_table_name_that_pushes_the_identifier_over_the_limit";
    let field = "an_equally_long_field_name_for_good_measure";
    let sql = unique_index_sql(table, field, &[]);
    let expected_name = unique_index_name(table, field, &[]);
    assert!(
        sql.contains(&format!(
            "CREATE UNIQUE INDEX {expected_name} ON {table} ({field});"
        )),
        "got:\n{sql}"
    );
}

#[test]
fn unique_index_name_disambiguates_coincidental_collision_with_plain_index() {
    // A plain index is named `idx_<table>_<name>`, so a field literally named `email_unique`
    // with `--index` collides with `email:unique`'s unique index `idx_users_email_unique`, and
    // the migration fails with "relation already exists".
    let colliding_field = fields(&["email_unique:String"]);
    let name = unique_index_name("users", "email", &colliding_field);
    assert_ne!(
        name, "idx_users_email_unique",
        "must disambiguate away from the name a same-named plain index \
             would already claim"
    );
    assert!(name.len() <= 63, "got {} bytes: {name}", name.len());
}

#[test]
fn unique_index_name_no_collision_stays_the_plain_name() {
    // The disambiguation in the test above must not fire when there's
    // nothing to collide with.
    let unrelated_fields = fields(&["age:i32"]);
    assert_eq!(
        unique_index_name("users", "email", &unrelated_fields),
        "idx_users_email_unique"
    );
}

#[test]
fn create_table_sql_unique_field_avoids_name_collision_with_plain_index() {
    let fields = fields(&["email:String:unique", "email_unique:String"]);
    let indexes: BTreeSet<String> = std::iter::once("email_unique".to_owned()).collect();
    let sql = create_table_sql_with_metadata_and_id(
        "users",
        &fields,
        &indexes,
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("CREATE INDEX idx_users_email_unique ON users (email_unique);"),
        "got:\n{sql}"
    );
    // The unique index is renamed away from the plain index's name. Matching the trailing
    // ` ON users (email);` keeps the plain index's line, which shares the name, from matching.
    assert!(
        !sql.contains("CREATE UNIQUE INDEX idx_users_email_unique ON users (email);"),
        "the unique index must not collide with the plain index's exact \
             name; got:\n{sql}"
    );
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_users_email_unique_")
            && sql.contains(" ON users (email);"),
        "the unique index must still exist, under a disambiguated name; \
             got:\n{sql}"
    );
}

#[test]
fn existing_schema_columns_parses_declared_column_names() {
    let schema = append_schema_table("", "users", &fields(&["email_unique:String"]));
    let columns = existing_schema_columns(&schema, "users");
    assert!(
        columns.contains(&"email_unique".to_owned()),
        "got: {columns:?}"
    );
    assert!(columns.contains(&"id".to_owned()), "got: {columns:?}");
    assert!(
        columns.contains(&"created_at".to_owned()),
        "got: {columns:?}"
    );
}

#[test]
fn existing_schema_columns_empty_for_unknown_table() {
    let schema = append_schema_table("", "users", &fields(&["email:String"]));
    assert!(existing_schema_columns(&schema, "posts").is_empty());
}

#[test]
fn add_columns_up_sql_avoids_name_collision_with_earlier_migrations_columns() {
    // `add_columns_up_sql` sees only the columns this migration adds. `src/schema.rs`, which
    // the generators keep in sync, tells it an earlier migration already added `email_unique`,
    // so the later `email:unique` avoids that name (#1032).
    let existing_schema = append_schema_table("", "users", &fields(&["email_unique:String"]));
    let sql = add_columns_up_sql("users", &fields(&["email:String:unique"]), &existing_schema);
    assert!(
        !sql.contains("CREATE UNIQUE INDEX idx_users_email_unique ON users (email);"),
        "must not collide with the pre-existing email_unique column's \
             plain index name; got:\n{sql}"
    );
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_users_email_unique_"),
        "the unique index must still exist, under a disambiguated name; \
             got:\n{sql}"
    );
}

#[test]
fn remove_columns_down_sql_avoids_name_collision_with_earlier_migrations_columns() {
    // `RemoveXFromY`'s rollback must avoid the same coincidental
    // collision `add_columns_up_sql` avoids above.
    let existing_schema = append_schema_table("", "users", &fields(&["email_unique:String"]));
    let sql = remove_columns_down_sql("users", &fields(&["email:String:unique"]), &existing_schema);
    assert!(
        !sql.contains("CREATE UNIQUE INDEX idx_users_email_unique ON users (email);"),
        "got:\n{sql}"
    );
    assert!(
        sql.contains("CREATE UNIQUE INDEX idx_users_email_unique_"),
        "got:\n{sql}"
    );
}

#[test]
fn add_columns_up_sql_emits_fk_constraint_and_index() {
    let sql = add_columns_up_sql("comments", &fields(&["post:references"]), "");
    assert!(
        sql.contains(
            "ALTER TABLE comments ADD COLUMN post_id BIGINT NOT NULL REFERENCES posts(id);"
        ),
        "got:\n{sql}"
    );
    assert!(
        sql.contains("CREATE INDEX idx_comments_post_id ON comments (post_id);"),
        "got:\n{sql}"
    );
}

#[test]
fn detect_add_migration() {
    match detect_migration_shape("AddTitleToPosts") {
        MigrationShape::AddColumns { table } => assert_eq!(table, "posts"),
        other => panic!("expected AddColumns, got {other:?}"),
    }
}

#[test]
fn detect_add_migration_pluralises_singular_subject() {
    match detect_migration_shape("AddBodyToPost") {
        MigrationShape::AddColumns { table } => assert_eq!(table, "posts"),
        other => panic!("expected AddColumns, got {other:?}"),
    }
}

#[test]
fn detect_encrypt_migration() {
    match detect_migration_shape("EncryptApiTokenOnAccounts") {
        MigrationShape::EncryptColumns { table, columns } => {
            assert_eq!(table, "accounts");
            assert_eq!(columns, vec!["api_token".to_string()]);
        }
        other => panic!("expected EncryptColumns, got {other:?}"),
    }
}

#[test]
fn encrypt_migration_documents_backfill_and_rollback() {
    let cols = vec!["api_token".to_string()];
    let up = encrypt_columns_up_sql("accounts", &cols);
    let down = encrypt_columns_down_sql("accounts", &cols);
    // up.sql documents the offline backfill + key configuration.
    assert!(up.contains("active_record_encryption"));
    assert!(up.contains("encrypt_text"));
    assert!(up.contains("autumn-safety: backfill"));
    assert!(up.contains("api_token"));
    // Bounded columns must be widened to TEXT before the envelope is stored.
    assert!(up.contains("ALTER TABLE accounts ALTER COLUMN api_token TYPE TEXT;"));
    // down.sql documents restoring plaintext from ciphertext given the keys.
    assert!(down.contains("decrypt_text"));
    assert!(down.contains("Rollback"));
    assert!(down.contains("api_token"));
}

#[test]
fn detect_remove_migration() {
    match detect_migration_shape("RemoveBodyFromPosts") {
        MigrationShape::RemoveColumns { table } => assert_eq!(table, "posts"),
        other => panic!("expected RemoveColumns, got {other:?}"),
    }
}

#[test]
fn detect_other_migration_is_empty() {
    assert!(matches!(
        detect_migration_shape("BackfillSomething"),
        MigrationShape::Empty
    ));
}

#[test]
fn detect_does_not_match_partial_keyword() {
    // `Tooling` should not match the `To` keyword since `o` after `To` is lowercase.
    assert!(matches!(
        detect_migration_shape("AddToolingForBuilds"),
        MigrationShape::Empty
    ));
}

#[test]
fn add_columns_up_sql_emits_alter_per_field() {
    let f = fields(&["title:String", "count:i32"]);
    let sql = add_columns_up_sql("posts", &f, "");
    assert!(sql.contains("ALTER TABLE posts ADD COLUMN title TEXT NOT NULL;"));
    assert!(sql.contains("ALTER TABLE posts ADD COLUMN count INTEGER NOT NULL;"));
}

#[test]
fn add_columns_up_sql_includes_safety_comment_for_not_null() {
    let f = fields(&["title:String"]);
    let sql = add_columns_up_sql("posts", &f, "");
    assert!(
        sql.contains("autumn-safety: potentially-blocking"),
        "NOT NULL column must carry a safety comment; got:\n{sql}"
    );
}

#[test]
fn add_columns_up_sql_no_safety_comment_for_nullable() {
    let f = fields(&["subtitle:Option<String>"]);
    let sql = add_columns_up_sql("posts", &f, "");
    assert!(
        !sql.contains("autumn-safety"),
        "nullable column must NOT carry a safety comment; got:\n{sql}"
    );
}

#[test]
fn remove_columns_up_sql_includes_safety_comment() {
    let f = fields(&["body:String"]);
    let sql = remove_columns_up_sql("posts", &f);
    assert!(
        sql.contains("autumn-safety: destructive"),
        "DROP COLUMN must carry a safety comment; got:\n{sql}"
    );
    assert!(sql.contains("ALTER TABLE posts DROP COLUMN body;"));
}

#[test]
fn remove_columns_down_sql_restores_fk_constraint_and_index_for_references_field() {
    // Rolling back `RemovePostFromComments post:references` restores the FK constraint and its
    // index, not just a bare BIGINT column (#1026).
    let f = fields(&["post:references"]);
    let sql = remove_columns_down_sql("comments", &f, "");
    assert!(
        sql.contains(
            "ALTER TABLE comments ADD COLUMN post_id BIGINT NOT NULL REFERENCES posts(id);"
        ),
        "got:\n{sql}"
    );
    assert!(
        sql.contains("CREATE INDEX idx_comments_post_id ON comments (post_id);"),
        "got:\n{sql}"
    );
}

#[test]
fn add_columns_down_sql_drops_in_reverse() {
    let f = fields(&["title:String", "count:i32"]);
    let sql = add_columns_down_sql("posts", &f);
    let title_pos = sql.find("DROP COLUMN title").unwrap();
    let count_pos = sql.find("DROP COLUMN count").unwrap();
    assert!(count_pos < title_pos);
}

/// `SQLite` refuses to `DROP COLUMN` while an index still references it, so the
/// down path must `DROP INDEX` before `DROP COLUMN` for a nullable
/// `references` field's auto-index (issue #1614). The DROP INDEX
/// name must match the CREATE INDEX name the up path generated.
#[test]
fn sqlite_add_columns_down_drops_reference_index_before_column() {
    let f = fields(&["author:references?"]);
    // The up path (SQLite) creates the plain auto-index for the nullable FK.
    let up = add_columns_up_sql_for(DatabaseBackend::Sqlite, "posts", &f, "").unwrap();
    assert!(
        up.contains("CREATE INDEX idx_posts_author_id ON posts (author_id);"),
        "up:\n{up}"
    );
    let down = add_columns_down_sql_for(DatabaseBackend::Sqlite, "posts", &f, "");
    let drop_idx = down
        .find("DROP INDEX idx_posts_author_id;")
        .expect("drop index");
    let drop_col = down
        .find("ALTER TABLE posts DROP COLUMN author_id;")
        .expect("drop column");
    assert!(
        drop_idx < drop_col,
        "DROP INDEX must precede DROP COLUMN:\n{down}"
    );
}

/// Retrofitting optimistic locking onto a shipped resource (issue #1318) is
/// the normal way a `lock_version` column arrives, and it only works if the
/// `ALTER TABLE ... ADD COLUMN` carries `DEFAULT 0`: the column is
/// DB-managed, so the generated `New{Model}` never names it and a bare
/// `NOT NULL` add would leave every later INSERT failing. The default also
/// backfills the existing rows, so the add needs neither the blocking-safety
/// banner nor the `SQLite` refusal a plain NOT NULL add gets.
#[test]
fn add_lock_version_column_carries_a_default_on_both_backends() {
    for (backend, sql_type) in [
        (DatabaseBackend::Postgres, "INTEGER"),
        (DatabaseBackend::Sqlite, "INTEGER"),
    ] {
        let f = fields(&["lock_version:i32"]);
        let up = add_columns_up_sql_for(backend, "posts", &f, "").unwrap();
        assert!(
            up.contains(&format!(
                "ALTER TABLE posts ADD COLUMN lock_version {sql_type} NOT NULL DEFAULT 0;"
            )),
            "{backend:?} up:\n{up}"
        );
        assert!(
            !up.contains("autumn-safety: potentially-blocking"),
            "a defaulted add backfills in one statement, so it is not blocking:\n{up}"
        );
    }
    // i64 keeps its own width.
    let f = fields(&["lock_version:i64"]);
    let up = add_columns_up_sql_for(DatabaseBackend::Postgres, "posts", &f, "").unwrap();
    assert!(
        up.contains("ADD COLUMN lock_version BIGINT NOT NULL DEFAULT 0;"),
        "up:\n{up}"
    );
}

/// The default is scoped to the real lock column: a nullable or
/// differently-typed `lock_version`, and any other NOT NULL column, keep the
/// pre-#1318 behaviour exactly.
#[test]
fn only_the_real_lock_version_column_gets_the_implicit_default() {
    let f = fields(&["views:i32"]);
    let up = add_columns_up_sql_for(DatabaseBackend::Postgres, "posts", &f, "").unwrap();
    assert!(
        up.contains("ADD COLUMN views INTEGER NOT NULL;"),
        "an ordinary NOT NULL add keeps the pre-#1318 DDL:\n{up}"
    );
    assert!(
        up.contains("autumn-safety: potentially-blocking"),
        "up:\n{up}"
    );

    let f = fields(&["lock_version:Option<i32>"]);
    let up = add_columns_up_sql_for(DatabaseBackend::Postgres, "posts", &f, "").unwrap();
    assert!(
        up.contains("ADD COLUMN lock_version INTEGER NULL;"),
        "a nullable column is not a lock version:\n{up}"
    );
}

/// Same for a nullable `unique` field: its `CREATE UNIQUE INDEX` must be
/// dropped before the column on `SQLite`, using the same derived index name.
#[test]
fn sqlite_add_columns_down_drops_unique_index_before_column() {
    let f = fields(&["email:Option<String>:unique"]);
    let up = add_columns_up_sql_for(DatabaseBackend::Sqlite, "users", &f, "").unwrap();
    assert!(
        up.contains("CREATE UNIQUE INDEX idx_users_email_unique ON users (email);"),
        "up:\n{up}"
    );
    let down = add_columns_down_sql_for(DatabaseBackend::Sqlite, "users", &f, "");
    let drop_idx = down
        .find("DROP INDEX idx_users_email_unique;")
        .expect("drop index");
    let drop_col = down
        .find("ALTER TABLE users DROP COLUMN email;")
        .expect("drop column");
    assert!(
        drop_idx < drop_col,
        "DROP INDEX must precede DROP COLUMN:\n{down}"
    );
}

/// Postgres cascades index drops with the column, so its down.sql stays
/// byte-for-byte identical to the legacy `DROP COLUMN`-only rollback — no
/// explicit `DROP INDEX`.
#[test]
fn postgres_add_columns_down_has_no_explicit_drop_index() {
    let f = fields(&["author:references?"]);
    let down = add_columns_down_sql_for(DatabaseBackend::Postgres, "posts", &f, "");
    assert_eq!(down, "ALTER TABLE posts DROP COLUMN author_id;\n");
    // And the Postgres-default test wrapper matches.
    assert_eq!(add_columns_down_sql("posts", &f), down);
}

/// Forward `RemoveColumns` path (issue #1614): `SQLite` refuses to
/// `DROP COLUMN` while an index still references it, and the generator
/// auto-indexes a `references` field, so the `SQLite` up.sql must `DROP INDEX`
/// before `DROP COLUMN`, using the same name the ADD path created.
#[test]
fn sqlite_remove_columns_up_drops_reference_index_before_column() {
    let f = fields(&["author:references?"]);
    let up = remove_columns_up_sql_for(DatabaseBackend::Sqlite, "posts", &f, "", &[]);
    let drop_idx = up
        .find("DROP INDEX IF EXISTS idx_posts_author_id;")
        .expect("drop index");
    let drop_col = up
        .find("ALTER TABLE posts DROP COLUMN author_id;")
        .expect("drop column");
    assert!(
        drop_idx < drop_col,
        "DROP INDEX must precede DROP COLUMN:\n{up}"
    );
}

/// Same for a `unique` field: its `CREATE UNIQUE INDEX` must be dropped
/// before the column on the `SQLite` forward `RemoveColumns` path, using the
/// same derived index name.
#[test]
fn sqlite_remove_columns_up_drops_unique_index_before_column() {
    let f = fields(&["email:Option<String>:unique"]);
    let up = remove_columns_up_sql_for(DatabaseBackend::Sqlite, "users", &f, "", &[]);
    let drop_idx = up
        .find("DROP INDEX IF EXISTS idx_users_email_unique;")
        .expect("drop index");
    let drop_col = up
        .find("ALTER TABLE users DROP COLUMN email;")
        .expect("drop column");
    assert!(
        drop_idx < drop_col,
        "DROP INDEX must precede DROP COLUMN:\n{up}"
    );
}

/// A column removed via a scaffold `--index <col>` field also has a
/// generator-created `idx_<table>_<col>` index, and the DSL/schema can't tell
/// after the fact whether the column carried a plain index. So on `SQLite`
/// every removed column emits `DROP INDEX IF EXISTS idx_<table>_<col>;`
/// before its `DROP COLUMN` (issue #1906 finding F10). `IF EXISTS` makes the
/// statement a safe no-op for a column that was never indexed.
#[test]
fn sqlite_remove_columns_up_drops_plain_index_before_column() {
    // `RemoveTitleFromPosts`: `title` was created via scaffold `--index`.
    let f = fields(&["title:String"]);
    let up = remove_columns_up_sql_for(DatabaseBackend::Sqlite, "posts", &f, "", &[]);
    let drop_idx = up
        .find("DROP INDEX IF EXISTS idx_posts_title;")
        .expect("drop index");
    let drop_col = up
        .find("ALTER TABLE posts DROP COLUMN title;")
        .expect("drop column");
    assert!(
        drop_idx < drop_col,
        "DROP INDEX IF EXISTS must precede DROP COLUMN:\n{up}"
    );
}

/// Postgres cascades index drops with the column, so its forward up.sql
/// stays byte-for-byte identical to the legacy `DROP COLUMN`-only output —
/// no explicit `DROP INDEX`, even for an indexed `references` field.
#[test]
fn postgres_remove_columns_up_has_no_explicit_drop_index() {
    let f = fields(&["author:references?"]);
    let up = remove_columns_up_sql_for(DatabaseBackend::Postgres, "posts", &f, "", &[]);
    assert!(!up.contains("DROP INDEX"), "up:\n{up}");
    assert!(up.contains("ALTER TABLE posts DROP COLUMN author_id;"));
    // And the Postgres-default test wrapper matches.
    assert_eq!(remove_columns_up_sql("posts", &f), up);
}

// ── enum field: CHECK constraint (issue #1030) ──────────────────────────

#[test]
fn create_table_emits_check_constraint_for_enum() {
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fields(&["status:enum{draft,published,archived}"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("status TEXT NOT NULL CHECK (status IN ('draft', 'published', 'archived'))"),
        "got:\n{sql}"
    );
}

#[test]
fn create_table_check_comes_after_default() {
    let mut defaults = BTreeMap::new();
    defaults.insert("status".to_owned(), "'draft'".to_owned());
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fields(&["status:enum{draft,published}"]),
        &BTreeSet::new(),
        &defaults,
        IdType::BigSerial,
    );
    assert!(
        sql.contains(
            "status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'published'))"
        ),
        "got:\n{sql}"
    );
}

#[test]
fn create_table_nullable_enum_check_allows_null() {
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fields(&["status:Option<enum{draft,published}>"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.contains("status TEXT NULL CHECK (status IN ('draft', 'published'))"),
        "got:\n{sql}"
    );
}

#[test]
fn add_columns_emits_check_constraint_for_enum() {
    let f = fields(&["status:enum{draft,published,archived}"]);
    let sql = add_columns_up_sql("posts", &f, "");
    assert!(
            sql.contains(
                "ALTER TABLE posts ADD COLUMN status TEXT NOT NULL CHECK (status IN ('draft', 'published', 'archived'));"
            ),
            "got:\n{sql}"
        );
}

#[test]
fn add_columns_down_drops_enum_column_plainly() {
    let f = fields(&["status:enum{draft,published}"]);
    let sql = add_columns_down_sql("posts", &f);
    assert_eq!(sql, "ALTER TABLE posts DROP COLUMN status;\n");
}

#[test]
fn non_enum_column_has_no_check_constraint() {
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fields(&["title:String"]),
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(!sql.contains("CHECK"), "got:\n{sql}");
}

#[test]
fn remove_columns_down_sql_restores_check_constraint_for_enum_field() {
    // Like the FK case above, rolling back `RemoveStatusFromPosts` restores the CHECK
    // constraint, not just a bare TEXT column.
    let f = fields(&["status:enum{draft,published,archived}"]);
    let sql = remove_columns_down_sql("posts", &f, "");
    assert!(
            sql.contains(
                "ALTER TABLE posts ADD COLUMN status TEXT NOT NULL CHECK (status IN ('draft', 'published', 'archived'));"
            ),
            "got:\n{sql}"
        );
}

#[test]
fn update_main_rs_inserts_mod_and_routes() {
    let original = r#"use autumn_web::prelude::*;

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
    let updated = update_main_rs(
        original,
        &["models", "routes", "schema"],
        &["routes::posts::index".to_owned()],
    );
    assert!(updated.contains("mod models;"));
    assert!(updated.contains("mod routes;"));
    assert!(updated.contains("mod schema;"));
    assert!(updated.contains("routes::posts::index"));
    assert!(updated.contains("index,")); // original entry preserved
}

#[test]
fn update_main_rs_preserves_inner_attributes() {
    // Crate-level inner attributes must precede every item, so `mod` items go after `#![...]`.
    let original = "#![allow(clippy::needless_pass_by_value)]\n\
#![deny(unsafe_code)]\n\
\n\
use autumn_web::prelude::*;\n\
\n\
#[autumn_web::main]\n\
async fn main() {\n\
    autumn_web::app().run().await;\n\
}\n";
    let updated = update_main_rs(original, &["models"], &[]);
    let attr_pos = updated.find("#![allow").unwrap();
    let mod_pos = updated.find("mod models;").unwrap();
    assert!(
        attr_pos < mod_pos,
        "crate inner attributes must stay above mod items:\n{updated}"
    );
    assert!(updated.contains("#![deny(unsafe_code)]"));
}

#[test]
fn update_main_rs_inserts_after_doc_comment_block() {
    let original = "//! Top-level docs.\n\
//! Continuation.\n\
\n\
use autumn_web::prelude::*;\n";
    let updated = update_main_rs(original, &["models"], &[]);
    let docs_pos = updated.find("//! Top-level docs.").unwrap();
    let mod_pos = updated.find("mod models;").unwrap();
    assert!(docs_pos < mod_pos);
}

#[test]
fn update_main_rs_idempotent() {
    let original = "mod models;\n\
mod routes;\n\
mod schema;\n\
\n\
use autumn_web::prelude::*;\n\
\n\
#[autumn_web::main]\n\
async fn main() {\n\
    autumn_web::app()\n\
        .routes(routes![\n\
            routes::posts::index,\n\
        ])\n\
        .run()\n\
        .await;\n\
}\n";
    let once = update_main_rs(
        original,
        &["models", "routes", "schema"],
        &["routes::posts::index".to_owned()],
    );
    let twice = update_main_rs(
        &once,
        &["models", "routes", "schema"],
        &["routes::posts::index".to_owned()],
    );
    assert_eq!(once, twice);
}

#[test]
fn update_main_rs_no_routes_macro_leaves_file_alone() {
    let original = "fn main() {}\n";
    let updated = update_main_rs(original, &[], &["foo".into()]);
    assert_eq!(updated, original);
}

// ── link_models_into_seed_bin (issue #1718) ───────────────────────────

/// The seed binary as `autumn new --with-seed` emits it: a `//!` doc block
/// followed by a `use` and the async `main`.
const SEED_BIN: &str = "\
//! Database seed binary.
//!
//!   autumn seed --count 200 --model Post
use autumn_web::seed::SeedContext;

#[autumn_web::main]
async fn main() {}
";

#[test]
fn link_seed_bin_injects_path_qualified_schema_and_models_mods() {
    let linked = link_models_into_seed_bin(SEED_BIN);
    assert!(
        linked.contains("#[path = \"../schema.rs\"]\nmod schema;"),
        "must inject a #[path]-qualified `mod schema;`:\n{linked}"
    );
    assert!(
        linked.contains("#[path = \"../models/mod.rs\"]\nmod models;"),
        "must inject a #[path]-qualified `mod models;`:\n{linked}"
    );
}

#[test]
fn link_seed_bin_inserts_after_inner_doc_block_not_before() {
    // `mod` items must follow the crate-level `//!` doc block, or the file
    // fails to parse.
    let linked = link_models_into_seed_bin(SEED_BIN);
    let doc_end = linked.find("use autumn_web::seed").unwrap();
    let mods_at = linked.find("mod schema;").unwrap();
    assert!(
        linked.find("//! Database seed binary.").unwrap() < mods_at,
        "mods must come after the doc comment: {linked}"
    );
    assert!(
        mods_at < doc_end,
        "mods must be inserted before the first ordinary item (`use`): {linked}"
    );
}

#[test]
fn link_seed_bin_is_idempotent() {
    let once = link_models_into_seed_bin(SEED_BIN);
    let twice = link_models_into_seed_bin(&once);
    assert_eq!(
        once, twice,
        "re-linking an already-linked seed bin is a no-op"
    );
}

#[test]
fn link_seed_bin_preserves_existing_declarations() {
    // A hand-written seed that already declares one module keeps that
    // declaration untouched and only the missing one is added.
    let existing = "\
//! seed
#[path = \"../models/mod.rs\"]
mod models;
use autumn_web::seed::SeedContext;
";
    let linked = link_models_into_seed_bin(existing);
    assert_eq!(
        linked.matches("mod models;").count(),
        1,
        "must not duplicate the pre-existing `mod models;`:\n{linked}"
    );
    assert!(
        linked.contains("mod schema;"),
        "must still add the missing `mod schema;`:\n{linked}"
    );
}

#[test]
fn link_seed_bin_no_change_when_both_present() {
    let existing = "\
//! seed
#[path = \"../schema.rs\"]
mod schema;
#[path = \"../models/mod.rs\"]
mod models;
use autumn_web::seed::SeedContext;
";
    assert_eq!(link_models_into_seed_bin(existing), existing);
}

#[test]
fn link_seed_bin_qualifies_a_hand_written_plain_mod() {
    // A plain `mod schema;` in `src/bin/seed.rs` resolves to `src/bin/schema.rs`, which does
    // not exist. Linking qualifies it with `#[path]` rather than leaving it broken or
    // duplicating it (#2669).
    let existing = "\
//! seed
mod schema;
mod models;
use autumn_web::seed::SeedContext;
";
    let linked = link_models_into_seed_bin(existing);
    assert!(
        linked.contains("#[path = \"../schema.rs\"]\nmod schema;"),
        "plain `mod schema;` must be #[path]-qualified:\n{linked}"
    );
    assert!(
        linked.contains("#[path = \"../models/mod.rs\"]\nmod models;"),
        "plain `mod models;` must be #[path]-qualified:\n{linked}"
    );
    assert_eq!(
        linked.matches("mod schema;").count(),
        1,
        "must not duplicate the qualified `mod schema;`:\n{linked}"
    );
    assert_eq!(
        linked.matches("mod models;").count(),
        1,
        "must not duplicate the qualified `mod models;`:\n{linked}"
    );
    // Qualifying is idempotent: a second link pass changes nothing.
    assert_eq!(
        link_models_into_seed_bin(&linked),
        linked,
        "re-linking a qualified seed bin is a no-op"
    );
}

#[test]
fn link_seed_bin_qualify_preserves_visibility_indentation_and_custom_path() {
    // Qualifying keeps the author's `pub` and indentation, and leaves a declaration that
    // already has `#[path]` (or any other attribute) untouched (#2669).
    let existing = "\
//! seed
    pub mod schema;
#[path = \"custom/schema.rs\"]
mod models;
#[cfg(feature = \"extra\")]
mod schemata;
use autumn_web::seed::SeedContext;
";
    let linked = link_models_into_seed_bin(existing);
    assert!(
        linked.contains("    #[path = \"../schema.rs\"]\n    pub mod schema;"),
        "the attribute must reuse the declaration's indentation and keep `pub`:\n{linked}"
    );
    assert!(
        linked.contains("#[path = \"custom/schema.rs\"]\nmod models;"),
        "a hand-written `#[path]` must be preserved:\n{linked}"
    );
    assert!(
        !linked.contains("../models/mod.rs"),
        "must not add a second `models` link:\n{linked}"
    );
    assert!(
        linked.contains("#[cfg(feature = \"extra\")]\nmod schemata;"),
        "an attribute-carrying non-seed declaration must be untouched:\n{linked}"
    );
    assert_eq!(
        link_models_into_seed_bin(&linked),
        linked,
        "re-linking is a no-op"
    );
}

#[test]
fn unlink_seed_bin_removes_a_qualified_hand_written_mod() {
    // Inverse of qualifying: a hand-written `mod schema;` that linking qualified is removed as
    // one block. Left bare it points at the missing `src/bin/schema.rs` and breaks
    // `cargo check --bins` (#2669).
    let existing = "\
//! seed
mod schema;
use autumn_web::seed::SeedContext;
";
    let linked = link_models_into_seed_bin(existing);
    let unlinked = unlink_models_from_seed_bin(&linked);
    assert!(
        !unlinked.contains("mod schema;") && !unlinked.contains("../schema.rs"),
        "the qualified block must be fully removed:\n{unlinked}"
    );
    assert!(
        unlinked.contains("use autumn_web::seed::SeedContext;"),
        "the original seed-binary items must be preserved:\n{unlinked}"
    );
}

#[test]
fn unlink_seed_bin_removes_qualified_pub_mods() {
    // Linking also qualifies `pub mod schema;` / `pub mod models;`, so unlinking removes those
    // blocks too, or `#[path]` points at the deleted files and `cargo check --bins` fails
    // (#2669).
    let existing = "\
//! seed
pub mod schema;
    pub mod models;
use autumn_web::seed::SeedContext;
";
    let linked = link_models_into_seed_bin(existing);
    assert!(
        linked.contains("#[path = \"../schema.rs\"]\npub mod schema;"),
        "link must qualify `pub mod schema;`:\n{linked}"
    );
    let unlinked = unlink_models_from_seed_bin(&linked);
    assert!(
        !unlinked.contains("mod schema;")
            && !unlinked.contains("mod models;")
            && !unlinked.contains("../schema.rs")
            && !unlinked.contains("../models/mod.rs"),
        "both qualified `pub mod` blocks must be fully removed:\n{unlinked}"
    );
    assert!(
        unlinked.contains("use autumn_web::seed::SeedContext;"),
        "the original seed-binary items must be preserved:\n{unlinked}"
    );
    assert_eq!(
        unlink_models_from_seed_bin(&unlinked),
        unlinked,
        "unlinking is idempotent"
    );
}

#[test]
fn link_seed_bin_qualify_skips_comment_separated_attribute() {
    // Rust attaches an attribute to its item across blank lines and comments, so a `#[path]`
    // separated from its `mod` is not plain. Qualifying it would add a second `#[path]`, and
    // unlinking would then leave the original dangling (#2669).
    let existing = "\
//! seed
#[path = \"custom/schema.rs\"]
// points at the hand-maintained schema
mod schema;

#[path = \"custom/models/mod.rs\"]

mod models;
use autumn_web::seed::SeedContext;
";
    let linked = link_models_into_seed_bin(existing);
    assert_eq!(
        linked, existing,
        "attribute-carrying declarations separated by comments/blank lines must be untouched:\n{linked}"
    );
}

#[test]
fn unlink_seed_bin_removes_the_injected_path_qualified_mods() {
    // Destroy-time inverse: a linked seed binary loses both injected
    // declarations (and their `#[path]` attributes), keeping every original
    // item, so nothing dangles at the deleted schema.rs/models/mod.rs.
    let linked = link_models_into_seed_bin(SEED_BIN);
    let unlinked = unlink_models_from_seed_bin(&linked);
    assert!(
        !unlinked.contains("mod schema;") && !unlinked.contains("mod models;"),
        "both injected `mod` declarations must be gone:\n{unlinked}"
    );
    assert!(
        !unlinked.contains("#[path = \"../schema.rs\"]")
            && !unlinked.contains("#[path = \"../models/mod.rs\"]"),
        "no dangling `#[path]` attributes may remain:\n{unlinked}"
    );
    // Original items survive.
    assert!(
        unlinked.contains("use autumn_web::seed::SeedContext;")
            && unlinked.contains("async fn main() {}")
            && unlinked.contains("//! Database seed binary."),
        "the original seed-binary items must be preserved:\n{unlinked}"
    );
}

#[test]
fn unlink_seed_bin_is_idempotent_and_noop_when_absent() {
    // No injected declarations to remove from a bare seed binary.
    assert_eq!(unlink_models_from_seed_bin(SEED_BIN), SEED_BIN);
    let linked = link_models_into_seed_bin(SEED_BIN);
    let once = unlink_models_from_seed_bin(&linked);
    let twice = unlink_models_from_seed_bin(&once);
    assert_eq!(
        once, twice,
        "re-unlinking an already-unlinked seed bin is a no-op"
    );
}

#[test]
fn unlink_seed_bin_leaves_hand_written_plain_mod_untouched() {
    // A plain `mod schema;` WITHOUT the injected `#[path]` attribute is the
    // author's own module, not this generator's injection — never strip it.
    let existing = "\
//! seed
mod schema;
use autumn_web::seed::SeedContext;
";
    assert_eq!(unlink_models_from_seed_bin(existing), existing);
}

#[test]
fn ensure_routes_entries_handles_empty_body() {
    let original = "fn main() {\n    routes![]\n}\n";
    let updated = ensure_routes_entries(original, &["foo".into()]);
    assert!(updated.contains("foo"));
}

#[test]
fn ensure_routes_entries_skips_routes_macro_in_comments() {
    // A comment mentioning `routes![]` must not receive the injected entries; editing it breaks
    // compilation.
    let original = "\
//! Register handlers with `.routes(routes![])` in main.
// e.g. routes![index]
fn main() {
    routes![]
}
";
    let updated = ensure_routes_entries(original, &["foo".into()]);
    assert!(
        updated.contains("//! Register handlers with `.routes(routes![])` in main."),
        "doc comment must be untouched: {updated}"
    );
    assert!(
        updated.contains("// e.g. routes![index]"),
        "line comment must be untouched: {updated}"
    );
    assert!(
        updated.contains("foo,"),
        "entry must land in the real macro: {updated}"
    );
    assert!(
        updated.rfind("foo,").unwrap() > updated.find("fn main()").unwrap(),
        "entry must be inside the macro in fn main, not in the comments: {updated}"
    );
}

#[test]
fn ensure_routes_entries_only_comment_matches_is_noop() {
    let original = "//! Add handlers via routes![].\nfn main() {}\n";
    let updated = ensure_routes_entries(original, &["foo".into()]);
    assert_eq!(updated, original);
}

#[test]
fn ensure_routes_entries_url_in_string_before_macro_is_code() {
    // The `//` in the URL string literal is content, not a comment
    // marker — the `routes![` on the same line is real code and must
    // receive the injected entry.
    let original =
        "fn main() {\n    let url = \"https://example.com\"; app.routes(routes![index]);\n}\n";
    let updated = ensure_routes_entries(original, &["foo".into()]);
    assert!(
        updated.contains("foo"),
        "routes![ after a URL string must be edited as code: {updated}"
    );
    assert!(
        updated.contains("\"https://example.com\""),
        "the string literal must be untouched: {updated}"
    );
}

#[test]
fn ensure_routes_entries_genuinely_commented_macro_still_skipped() {
    // A real line comment before `routes![` must still be skipped, even
    // when the comment itself contains quotes.
    let original = "\
// see \"docs\": routes![index]
fn main() {
    routes![]
}
";
    let updated = ensure_routes_entries(original, &["foo".into()]);
    assert!(
        updated.contains("// see \"docs\": routes![index]"),
        "comment must be untouched: {updated}"
    );
    assert!(
        updated.rfind("foo").unwrap() > updated.find("fn main()").unwrap(),
        "entry must land in the real macro, not the comment: {updated}"
    );
}

#[test]
fn ensure_routes_entries_slashes_in_string_with_macro_on_line() {
    // A string literal containing `//` followed by a real macro use on
    // the same line: the escaped quote must not flip the string state.
    let original = "fn main() {\n    let s = \"say \\\"// not a comment\\\"\"; app.routes(routes![index]);\n}\n";
    let updated = ensure_routes_entries(original, &["foo".into()]);
    assert!(
        updated.contains("foo"),
        "escaped quotes in a string must not hide the real macro: {updated}"
    );
}

#[test]
fn remove_routes_entries_with_prefix_skips_commented_macro() {
    let original = "\
// routes![channels::chat::chat_page]
fn main() {
    routes![
        channels::chat::chat_page,
        index,
    ]
}
";
    let updated = remove_routes_entries_with_prefix(original, "channels::chat::");
    assert!(
        updated.contains("// routes![channels::chat::chat_page]"),
        "comment must be untouched: {updated}"
    );
    assert!(updated.contains("index,"));
    assert!(
        !updated.contains("routes![\n        channels::chat::chat_page"),
        "real entry must be removed: {updated}"
    );
}

// ── remove_routes_entries_with_prefix ──────────────────────────────────

#[test]
fn remove_routes_entries_with_prefix_drops_matching_entries() {
    let original = "fn main() {\n    routes![\n        index,\n        channels::chat::chat_page,\n        channels::chat::chat_events,\n        channels::chat::chat_publish,\n    ]\n}\n";
    let updated = remove_routes_entries_with_prefix(original, "channels::chat::");
    assert!(updated.contains("index,"));
    assert!(!updated.contains("channels::chat::chat_page"));
    assert!(!updated.contains("channels::chat::chat_events"));
    assert!(!updated.contains("channels::chat::chat_publish"));
}

#[test]
fn remove_routes_entries_with_prefix_leaves_other_prefixes_untouched() {
    let original = "fn main() {\n    routes![\n        channels::chat::chat_page,\n        channels::notifications::notifications_page,\n    ]\n}\n";
    let updated = remove_routes_entries_with_prefix(original, "channels::chat::");
    assert!(!updated.contains("channels::chat::chat_page"));
    assert!(updated.contains("channels::notifications::notifications_page"));
}

#[test]
fn remove_routes_entries_with_prefix_is_noop_when_nothing_matches() {
    let original = "fn main() {\n    routes![index, hello]\n}\n";
    let updated = remove_routes_entries_with_prefix(original, "channels::chat::");
    assert_eq!(updated, original);
}

#[test]
fn remove_routes_entries_with_prefix_no_routes_macro_leaves_file_alone() {
    let original = "fn main() {}\n";
    let updated = remove_routes_entries_with_prefix(original, "channels::chat::");
    assert_eq!(updated, original);
}

#[test]
fn remove_then_ensure_routes_entries_composes_for_transport_switch() {
    // A channel regenerated with `--force` from SSE to WS routes must not keep the stale SSE
    // entries.
    let original = "fn main() {\n    routes![\n        channels::chat::chat_page,\n        channels::chat::chat_events,\n        channels::chat::chat_publish,\n    ]\n}\n";
    let stripped = remove_routes_entries_with_prefix(original, "channels::chat::");
    let updated = ensure_routes_entries(
        &stripped,
        &[
            "channels::chat::chat_ws".to_owned(),
            "channels::chat::chat_publish".to_owned(),
        ],
    );
    assert!(!updated.contains("chat_page"));
    assert!(!updated.contains("chat_events"));
    assert!(updated.contains("channels::chat::chat_ws"));
    assert!(updated.contains("channels::chat::chat_publish"));
}

// ── add_mail_preview_to_app ───────────────────────────────────────────

fn app_main() -> &'static str {
    "use autumn_web::prelude::*;\n\
         \n\
         #[autumn_web::main]\n\
         async fn main() {\n\
             autumn_web::app()\n\
                 .routes(routes![index])\n\
                 .run()\n\
                 .await;\n\
         }\n"
}

#[test]
fn add_mail_preview_inserts_before_run() {
    let updated = add_mail_preview_to_app(app_main(), "mailers::welcome::WelcomeMailer");
    assert!(
        updated.contains("mail_previews![mailers::welcome::WelcomeMailer]"),
        "must insert mail_previews call: {updated}"
    );
    let preview_pos = updated.find("mail_previews").unwrap();
    let run_pos = updated.find(".run()").unwrap();
    assert!(
        preview_pos < run_pos,
        "mail_previews must appear before .run(): {updated}"
    );
}

#[test]
fn add_mail_preview_idempotent() {
    let first = add_mail_preview_to_app(app_main(), "mailers::welcome::WelcomeMailer");
    let second = add_mail_preview_to_app(&first, "mailers::welcome::WelcomeMailer");
    assert_eq!(first, second, "second call must be a no-op");
}

#[test]
fn add_mail_preview_augments_existing_call() {
    let after_first = add_mail_preview_to_app(app_main(), "mailers::welcome::WelcomeMailer");
    let after_second = add_mail_preview_to_app(&after_first, "mailers::notify::NotifyMailer");
    assert!(after_second.contains("mailers::welcome::WelcomeMailer"));
    assert!(after_second.contains("mailers::notify::NotifyMailer"));
    assert_eq!(
        after_second.matches("mail_previews![").count(),
        1,
        "must not duplicate the mail_previews![] call: {after_second}"
    );
}

#[test]
fn add_mail_preview_preserves_run_await() {
    let updated = add_mail_preview_to_app(app_main(), "mailers::welcome::WelcomeMailer");
    assert!(updated.contains(".run()"), ".run() must still be present");
    assert!(updated.contains(".await;"), ".await must still be present");
}

// ── add_jobs_registration_to_app ─────────────────────────────────────

#[test]
fn add_jobs_registration_inserts_before_run() {
    let updated = add_jobs_registration_to_app(app_main());
    assert!(
        updated.contains(".jobs(jobs::registered_jobs())"),
        "must insert .jobs call: {updated}"
    );
    let jobs_pos = updated.find(".jobs(").unwrap();
    let run_pos = updated.find(".run()").unwrap();
    assert!(
        jobs_pos < run_pos,
        ".jobs() must appear before .run(): {updated}"
    );
}

#[test]
fn add_jobs_registration_idempotent() {
    let first = add_jobs_registration_to_app(app_main());
    let second = add_jobs_registration_to_app(&first);
    assert_eq!(first, second, "second call must be a no-op");
}

#[test]
fn add_jobs_registration_preserves_run_await() {
    let updated = add_jobs_registration_to_app(app_main());
    assert!(updated.contains(".run()"), ".run() must still be present");
    assert!(updated.contains(".await;"), ".await must still be present");
}

#[test]
fn add_jobs_registration_single_call_even_with_two_jobs() {
    let after_first = add_jobs_registration_to_app(app_main());
    // Simulates running generate job a second time — .jobs(...) is already there.
    let after_second = add_jobs_registration_to_app(&after_first);
    assert_eq!(
        after_second
            .matches(".jobs(jobs::registered_jobs())")
            .count(),
        1,
        "must not duplicate the .jobs() call"
    );
}

// ── augment_registered_jobs ───────────────────────────────────────────

#[test]
fn augment_registered_jobs_creates_fn_when_absent() {
    let mod_rs = "pub mod send_welcome_email;\n";
    let updated = augment_registered_jobs(mod_rs, "send_welcome_email::send_welcome_email");
    assert!(
        updated.contains("pub fn registered_jobs()"),
        "must create registered_jobs fn: {updated}"
    );
    assert!(
        updated.contains("jobs![send_welcome_email::send_welcome_email]"),
        "must include the new entry: {updated}"
    );
}

#[test]
fn augment_registered_jobs_splices_into_existing() {
    let mod_rs = "pub mod send_welcome_email;\n\n\
            #[must_use]\n\
            pub fn registered_jobs() -> Vec<autumn_web::job::JobInfo> {\n    \
                autumn_web::jobs![send_welcome_email::send_welcome_email]\n}\n";
    let updated = augment_registered_jobs(mod_rs, "post_notification::post_notification");
    assert!(
        updated.contains("send_welcome_email::send_welcome_email"),
        "must preserve existing entry"
    );
    assert!(
        updated.contains("post_notification::post_notification"),
        "must include new entry"
    );
    assert_eq!(
        updated.matches("jobs![").count(),
        1,
        "must not duplicate jobs![]: {updated}"
    );
}

#[test]
fn augment_registered_jobs_idempotent() {
    let mod_rs = "pub mod send_welcome_email;\n\n\
            #[must_use]\n\
            pub fn registered_jobs() -> Vec<autumn_web::job::JobInfo> {\n    \
                autumn_web::jobs![send_welcome_email::send_welcome_email]\n}\n";
    let second = augment_registered_jobs(mod_rs, "send_welcome_email::send_welcome_email");
    assert_eq!(mod_rs, second, "duplicate entry must be a no-op");
}

#[test]
fn augment_registered_jobs_no_double_comma_with_trailing_comma() {
    // cargo fmt may produce trailing commas inside multi-line macro bodies.
    let mod_rs = "pub fn registered_jobs() -> Vec<autumn_web::job::JobInfo> {\n    \
            autumn_web::jobs![\n        send_welcome_email::send_welcome_email,\n    ]\n}\n";
    let updated = augment_registered_jobs(mod_rs, "post_notification::post_notification");
    assert!(
        !updated.contains(",,"),
        "must not produce double comma: {updated}"
    );
    assert!(
        updated.contains("post_notification::post_notification"),
        "must include new entry"
    );
}

#[test]
fn augment_registered_jobs_empty_mod_rs_creates_full_fn() {
    let updated = augment_registered_jobs("", "foo::foo");
    assert!(updated.contains("pub fn registered_jobs()"));
    assert!(updated.contains("jobs![foo::foo]"));
}

// ── remove_job_entry / remove_jobs_registration_from_app (destroy, #1048) ──

#[test]
fn remove_job_entry_restores_original_when_it_was_the_only_one() {
    let base = "pub mod send_welcome_email;\n";
    let after_add = augment_registered_jobs(base, "send_welcome_email::send_welcome_email");
    assert_ne!(after_add, base);
    assert_eq!(
        remove_job_entry(&after_add, "send_welcome_email::send_welcome_email"),
        base
    );
}

#[test]
fn remove_job_entry_keeps_other_entries() {
    let base = "pub mod send_welcome_email;\n";
    let with_one = augment_registered_jobs(base, "send_welcome_email::send_welcome_email");
    let with_both = augment_registered_jobs(&with_one, "post_notification::post_notification");
    let reverted = remove_job_entry(&with_both, "post_notification::post_notification");
    assert!(reverted.contains("send_welcome_email::send_welcome_email"));
    assert!(!reverted.contains("post_notification::post_notification"));
}

#[test]
fn remove_job_entry_is_idempotent_when_absent() {
    let base = "pub mod send_welcome_email;\n";
    assert_eq!(remove_job_entry(base, "nonexistent::nonexistent"), base);
}

#[test]
fn remove_jobs_registration_from_app_restores_original() {
    let base = "fn main() {\n    App::new()\n        .run()\n}\n";
    let after_add = add_jobs_registration_to_app(base);
    assert_ne!(after_add, base);
    assert_eq!(remove_jobs_registration_from_app(&after_add), base);
}

#[test]
fn remove_jobs_registration_from_app_is_idempotent_when_absent() {
    let base = "fn main() {\n    App::new()\n        .run()\n}\n";
    assert_eq!(remove_jobs_registration_from_app(base), base);
}

#[test]
fn remove_mail_preview_from_app_restores_original_when_only_entry() {
    let base = "fn main() {\n    App::new()\n        .run()\n}\n";
    let after_add = add_mail_preview_to_app(base, "WelcomeMailer");
    assert_ne!(after_add, base);
    assert_eq!(
        remove_mail_preview_from_app(&after_add, "WelcomeMailer"),
        base
    );
}

#[test]
fn remove_mail_preview_from_app_keeps_other_entries() {
    let base = "fn main() {\n    App::new()\n        .run()\n}\n";
    let with_one = add_mail_preview_to_app(base, "WelcomeMailer");
    let with_both = add_mail_preview_to_app(&with_one, "ReceiptMailer");
    let reverted = remove_mail_preview_from_app(&with_both, "ReceiptMailer");
    assert!(reverted.contains("WelcomeMailer"));
    assert!(!reverted.contains("ReceiptMailer"));
}

#[test]
fn remove_mail_preview_from_app_removes_a_rustfmt_wrapped_call() {
    // rustfmt wraps `.mail_previews(mail_previews![...])` across lines once it has a few
    // mailers. Line-start matching would strip only the opening line and leave
    // `WelcomeMailer,` / `])` behind.
    let src = "fn main() {\n    App::new()\n        .mail_previews(mail_previews![\n            WelcomeMailer,\n        ])\n        .run()\n}\n";
    let updated = remove_mail_preview_from_app(src, "WelcomeMailer");
    assert!(
        !updated.contains("mail_previews"),
        "the whole call must be removed once its only entry is gone, got:\n{updated}"
    );
    assert_eq!(updated, "fn main() {\n    App::new()\n        .run()\n}\n");
}

#[test]
fn remove_mail_preview_from_app_keeps_other_entry_in_a_rustfmt_wrapped_call() {
    let src = "fn main() {\n    App::new()\n        .mail_previews(mail_previews![\n            WelcomeMailer,\n            ReceiptMailer,\n        ])\n        .run()\n}\n";
    let updated = remove_mail_preview_from_app(src, "WelcomeMailer");
    assert!(
        updated.contains("mail_previews"),
        "the call must survive while another entry remains, got:\n{updated}"
    );
    assert!(updated.contains("ReceiptMailer"));
    assert!(!updated.contains("WelcomeMailer"));
}

#[test]
fn remove_mail_preview_from_app_is_idempotent_when_absent() {
    let base = "fn main() {\n    App::new()\n        .run()\n}\n";
    assert_eq!(remove_mail_preview_from_app(base, "WelcomeMailer"), base);
}

// ── ensure_autumn_web_feature ─────────────────────────────────────────

/// The `SQLite` decimal `CHECK` is SQL, so it is tested by running it —
/// against a real in-memory `SQLite`, not by matching the string (issue
/// #1924). Covers the digit budgets it exists for, and the malformed text
/// that an earlier version admitted: a value that satisfies the constraint
/// but fails `SqliteDecimal::from_sql` is a row nothing can load.
#[test]
fn sqlite_decimal_check_enforces_precision_scale_and_shape() {
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    let mut conn = diesel::SqliteConnection::establish(":memory:").expect("in-memory sqlite");
    // `decimal{10,2}`: at most 8 integer digits and 2 fractional.
    let check = sqlite_decimal_check("price", 10, 2);
    conn.batch_execute(&format!("CREATE TABLE t (price TEXT NULL {check})"))
        .expect("the generated CHECK must be valid SQLite SQL");

    let accepts = |conn: &mut diesel::SqliteConnection, value: &str| {
        diesel::sql_query(format!("INSERT INTO t (price) VALUES ('{value}')"))
            .execute(conn)
            .is_ok()
    };

    for value in ["0", "0.1", "19.99", "-19.99", "12345678.99", "-0.01"] {
        assert!(accepts(&mut conn, value), "`{value}` is in range");
    }
    // Over budget, malformed, or not canonical (#2636). SQLite compares TEXT byte for byte, so
    // a non-canonical spelling misses the `find_by_*` equality lookups, and a `:unique` index
    // would admit two spellings of one value. Only what `Decimal::normalize` writes may pass.
    for value in SQLITE_DECIMAL_10_2_REJECTS {
        assert!(!accepts(&mut conn, value), "`{value}` must be rejected");
    }
    // The canonical spellings of those same values stay accepted.
    for value in ["19.9", "0.1", "19", "7.5", "0", "0.5", "-0.5", "10", "100"] {
        assert!(
            accepts(&mut conn, value),
            "`{value}` is canonical and must be accepted"
        );
    }

    // A BLOB whose bytes spell a valid decimal is the one case TEXT affinity does not convert.
    // It stays a blob, which `FromSql<Text, Sqlite>` refuses, so the CHECK must reject it.
    assert!(
        diesel::sql_query("INSERT INTO t (price) VALUES (x'31392e3939')")
            .execute(&mut conn)
            .is_err(),
        "a blob spelling `19.99` must be rejected: TEXT affinity does not convert it"
    );
    // Unquoted numeric literals ARE converted by TEXT affinity, so they are
    // stored as text and load fine — the CHECK must not reject them.
    for literal in ["19.99", "19", "-0.01"] {
        assert!(
            diesel::sql_query(format!("INSERT INTO t (price) VALUES ({literal})"))
                .execute(&mut conn)
                .is_ok(),
            "`{literal}` is converted to TEXT by affinity and must be accepted"
        );
    }

    // NULL is the column's own business, not the CHECK's.
    assert!(
        diesel::sql_query("INSERT INTO t (price) VALUES (NULL)")
            .execute(&mut conn)
            .is_ok(),
        "NULL must pass; NOT NULL decides that"
    );
}

#[test]
fn ensure_feature_status_reports_not_found_when_dep_absent() {
    // No `autumn-web` dependency at all → status `false` so callers can warn.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nserde = \"1\"\n";
    let (out, applied) = ensure_autumn_web_feature_status(cargo, "db");
    assert!(!applied, "absent dependency must report not-applied");
    assert_eq!(
        out, cargo,
        "an unlocatable dependency leaves the toml untouched"
    );
}

#[test]
fn ensure_feature_status_reports_applied_when_present() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n";
    let (_, added) = ensure_autumn_web_feature_status(cargo, "db");
    assert!(added, "adding the feature to a present dep reports applied");
    // Idempotent re-run still reports applied (feature already present).
    let once = ensure_autumn_web_feature(cargo, "db");
    let (_, again) = ensure_autumn_web_feature_status(&once, "db");
    assert!(again, "an already-present feature still reports applied");
}

#[test]
fn ensure_feature_transforms_bare_string_dep() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "must add mail feature: {updated}"
    );
    assert!(
        updated.contains("version"),
        "must preserve version: {updated}"
    );
}

#[test]
fn ensure_feature_idempotent_bare_string() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n";
    let once = ensure_autumn_web_feature(cargo, "mail");
    let twice = ensure_autumn_web_feature(&once, "mail");
    assert_eq!(once, twice, "second call must be a no-op");
}

#[test]
fn ensure_feature_adds_to_existing_features_list() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\n\
                     autumn-web = { version = \"0.6\", features = [\"db\"] }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(updated.contains("\"mail\""));
    assert!(updated.contains("\"db\""), "must preserve existing feature");
}

#[test]
fn ensure_feature_adds_features_key_when_absent() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\n\
                     autumn-web = { version = \"0.6\" }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "must add features key: {updated}"
    );
}

#[test]
fn ensure_feature_idempotent_inline_table() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\n\
                     autumn-web = { version = \"0.6\", features = [\"mail\"] }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert_eq!(cargo, updated, "already-present feature must be a no-op");
}

#[test]
fn ensure_feature_ignores_unrelated_deps() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\n\
                     serde = \"1\"\nautumn-web = \"0.6\"\ntracing = \"0.1\"\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("serde = \"1\""),
        "unrelated dep must be preserved"
    );
    assert!(updated.contains("\"mail\""));
}

#[test]
fn ensure_feature_returns_unchanged_when_autumn_web_absent() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nserde = \"1\"\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert_eq!(cargo, updated, "no autumn-web dep → must be a no-op");
}

#[test]
fn ensure_feature_dep_without_closing_brace_uses_fallback() {
    // Malformed line — none of the three forms match, fallback returns unchanged.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = malformed\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(updated.contains("autumn-web = malformed"));
}

#[test]
fn ensure_feature_multiline_section_adds_to_existing_features() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies.autumn-web]\nversion = \"0.6\"\nfeatures = [\"db\"]\n";
    let updated = ensure_autumn_web_feature(cargo, "inbound-mailgun");
    assert!(
        updated.contains("\"inbound-mailgun\""),
        "must add feature to section: {updated}"
    );
    assert!(updated.contains("\"db\""), "must preserve existing feature");
}

#[test]
fn ensure_feature_multiline_section_inserts_features_when_absent() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies.autumn-web]\nversion = \"0.6\"\n";
    let updated = ensure_autumn_web_feature(cargo, "inbound-mailgun");
    assert!(
        updated.contains("\"inbound-mailgun\""),
        "must insert features line: {updated}"
    );
}

#[test]
fn ensure_feature_multiline_section_idempotent() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies.autumn-web]\nversion = \"0.6\"\nfeatures = [\"inbound-mailgun\"]\n";
    let updated = ensure_autumn_web_feature(cargo, "inbound-mailgun");
    assert_eq!(
        cargo, updated,
        "already-present feature in section must be a no-op"
    );
}

#[test]
fn ensure_feature_trailing_comment_on_string_dep() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\" # framework\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "must add feature despite trailing comment: {updated}"
    );
    assert!(
        updated.contains("version"),
        "must preserve version: {updated}"
    );
}

#[test]
fn ensure_feature_trailing_comma_in_features_list() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = { version = \"0.6\", features = [\"db\",] }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "must add feature after trailing comma: {updated}"
    );
    assert!(
        !updated.contains(",,"),
        "must not produce double comma: {updated}"
    );
}

#[test]
fn ensure_feature_dotted_workspace_inserts_features_line() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web.workspace = true\n";
    let updated = ensure_autumn_web_feature(cargo, "inbound-mailgun");
    assert!(
        updated.contains("\"inbound-mailgun\""),
        "must insert features line: {updated}"
    );
    assert!(
        updated.contains("autumn-web.features"),
        "must use dotted key form: {updated}"
    );
}

#[test]
fn ensure_feature_dotted_workspace_existing_features_line_spliced() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web.workspace = true\nautumn-web.features = [\"db\"]\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "must splice into existing features line: {updated}"
    );
    assert!(
        updated.contains("\"db\""),
        "must preserve existing feature: {updated}"
    );
}

#[test]
fn ensure_feature_dotted_workspace_idempotent() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web.workspace = true\nautumn-web.features = [\"inbound-mailgun\"]\n";
    let updated = ensure_autumn_web_feature(cargo, "inbound-mailgun");
    assert_eq!(cargo, updated, "already-present feature must be a no-op");
}

#[test]
fn ensure_feature_ignores_commented_features() {
    let cargo_multiline = "[package]\nname=\"x\"\n\n[dependencies.autumn-web]\nversion = \"0.6\"\n# features = [\"inbound-mailgun\"]\n";
    let updated_multiline = ensure_autumn_web_feature(cargo_multiline, "inbound-mailgun");
    assert!(updated_multiline.contains("features = [\"inbound-mailgun\"]"));

    let cargo_dotted = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web.workspace = true\n# autumn-web.features = [\"inbound-mailgun\"]\n";
    let updated_dotted = ensure_autumn_web_feature(cargo_dotted, "inbound-mailgun");
    assert!(updated_dotted.contains("autumn-web.features = [\"inbound-mailgun\"]"));

    let cargo_inline = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = {\n  version = \"0.6\",\n  # features = [\"inbound-mailgun\"]\n}\n";
    let updated_inline = ensure_autumn_web_feature(cargo_inline, "inbound-mailgun");
    assert!(updated_inline.contains("features = [\"inbound-mailgun\"]"));
}

#[test]
fn ensure_feature_multiline_inline_table_inserts_features() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = {\n  version = \"0.6\"\n}\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "must add feature to multiline inline table: {updated}"
    );
    assert!(
        updated.contains("version = \"0.6\","),
        "must add trailing comma to preceding entry: {updated}"
    );
}

#[test]
fn ensure_feature_package_alias_dep_skipped_for_non_autumn_web_alias() {
    // An alias whose name does not normalise to `autumn_web` (e.g. `aw`)
    // must be skipped — the generated code imports `autumn_web::`, so adding
    // the feature to a crate named `aw` would leave the project uncompilable.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\naw = { package = \"autumn-web\", version = \"0.6\" }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert_eq!(
        cargo, updated,
        "non-autumn_web alias must be left unchanged"
    );
}

#[test]
fn ensure_feature_package_alias_dep_autumn_web_alias() {
    // An alias explicitly named `autumn_web` (with underscore) and
    // `package = "autumn-web"` is compatible with generated imports.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web = { package = \"autumn-web\", version = \"0.6\" }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "autumn_web alias must have feature added: {updated}"
    );
}

#[test]
fn ensure_feature_package_alias_dep_idempotent() {
    // Same as above but the feature is already present; must be a no-op.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web = { package = \"autumn-web\", version = \"0.6\", features = [\"mail\"] }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert_eq!(cargo, updated, "already-present feature must be a no-op");
}

/// `declares_package` must accept TOML-quoted `package` keys (Codex review
/// on #2771): `"package" = "autumn-web"` is valid TOML that Cargo treats
/// as the same key, so the rename gate in `ensure_autumn_web_*_feature`
/// must not miss it.
#[test]
fn declares_package_accepts_quoted_keys() {
    assert!(declares_package("package = \"autumn-web\"", "autumn-web"));
    assert!(declares_package(
        "\"package\" = \"autumn-web\"",
        "autumn-web"
    ));
    assert!(declares_package("'package' = 'autumn-web'", "autumn-web"));
    assert!(declares_package(
        "version = \"0.3\", \"package\" = \"autumn-web\"",
        "autumn-web"
    ));
    assert!(declares_package(
        "{ version = \"0.3\", 'package' = \"autumn-web\" }",
        "autumn-web"
    ));
}

#[test]
fn declares_package_still_rejects_non_package_keys() {
    assert!(!declares_package("version = \"0.3\"", "autumn-web"));
    assert!(!declares_package(
        "packaging = \"autumn-web\"",
        "autumn-web"
    ));
    assert!(!declares_package(
        "\"packaging\" = \"autumn-web\"",
        "autumn-web"
    ));
    assert!(!declares_package(
        "package = \"some-other-crate\"",
        "autumn-web"
    ));
}

#[test]
fn ensure_feature_package_alias_dep_autumn_web_alias_quoted_key() {
    // Same as `ensure_feature_package_alias_dep_autumn_web_alias`, with the `package` key
    // quoted, which Cargo accepts.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web = { \"package\" = \"autumn-web\", version = \"0.6\" }\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "autumn_web alias with quoted package key must have feature added: {updated}"
    );
}

#[test]
fn ensure_feature_commented_dep_line_is_skipped() {
    // A commented-out dep like `# aw = { package = "autumn-web" }` is ignored; the real dep
    // below is updated.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\n# aw = { package = \"autumn-web\", version = \"0.6\" }\nautumn-web = \"0.6\"\n";
    let updated = ensure_autumn_web_feature(cargo, "inbound-mailgun");
    assert!(
        updated.contains("# aw = { package"),
        "comment line must be preserved as-is: {updated}"
    );
    let real_dep_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("autumn-web") && !l.trim_start().starts_with('#'))
        .unwrap_or("");
    assert!(
        real_dep_line.contains("\"inbound-mailgun\""),
        "feature must be added to the real dep line: {real_dep_line}"
    );
}

#[test]
fn ensure_feature_multiline_inline_table_idempotent() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = {\n  version = \"0.6\",\n  features = [\"mail\"]\n}\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert_eq!(cargo, updated, "already-present feature must be a no-op");
}

#[test]
fn ensure_feature_multiline_section_trailing_comment_on_header() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies.autumn-web] # pinned\nversion = \"0.6\"\n";
    let updated = ensure_autumn_web_feature(cargo, "mail");
    assert!(
        updated.contains("\"mail\""),
        "must handle trailing comment on section header: {updated}"
    );
}

#[test]
fn add_mail_preview_unclosed_bracket_returns_unchanged() {
    // Malformed source: `mail_previews![` with no closing `]`.
    let src = "app()\n    .mail_previews(mail_previews![Foo)\n    .run()\n    .await;\n";
    let updated = add_mail_preview_to_app(src, "Bar");
    assert_eq!(src, updated);
}

#[test]
fn add_mail_preview_no_run_returns_string_with_preview_appended() {
    // Source with no `.run()` call — insertion is skipped, function still returns.
    let src = "app()\n    .routes(routes![index])\n";
    let updated = add_mail_preview_to_app(src, "mailers::welcome::WelcomeMailer");
    assert!(
        !updated.contains("mail_previews"),
        "no insertion point → no insertion"
    );
}

#[test]
fn test_singularize_simple() {
    assert_eq!(singularize("posts"), "post");
    assert_eq!(singularize("categories"), "category");
    assert_eq!(singularize("wishes"), "wish");
    assert_eq!(singularize("test_search_records"), "test_search_record");
}

#[test]
fn test_parse_model_search_config_simple() {
    let content = r#"
#[autumn_web::model(table = "test_search_records")]
#[searchable(language = "english")]
#[derive(PartialEq, Eq)]
pub struct SearchRecord {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (lang, fields) = parse_model_search_config(content).unwrap();
    assert_eq!(lang, "english");
    assert_eq!(
        fields,
        vec![("title".to_string(), 'A'), ("body".to_string(), 'B'),]
    );
}

#[test]
fn test_parse_model_search_config_robustness() {
    let content_spaceless = r#"
#[autumn_web::model(table = "test_search_records")]
#[searchable(language="english")]
pub struct SearchRecord {
    #[id]
    pub id: i64,
    #[searchable]
    pub title: String,
}
"#;
    let (lang, fields) = parse_model_search_config(content_spaceless).unwrap();
    assert_eq!(lang, "english");
    assert_eq!(fields, vec![("title".to_string(), 'D')]);

    // An unweighted field must not inherit a later field's weight.
    let content_leakage = r#"
#[autumn_web::model(table = "test_search_records")]
#[searchable(language = "simple")]
pub struct SearchRecord {
    #[id]
    pub id: i64,
    #[searchable]
    pub title: String,
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (_, fields) = parse_model_search_config(content_leakage).unwrap();
    assert_eq!(
        fields,
        vec![
            ("title".to_string(), 'D'), // title MUST NOT inherit B from body!
            ("body".to_string(), 'B'),
        ]
    );

    // `#[searchable]` inside line and block comments is ignored.
    let content_comments = r#"
#[autumn_web::model(table = "test_search_records")]
#[searchable(language = "english")]
pub struct SearchRecord {
    #[id]
    pub id: i64,
    // #[searchable(weight = "A")]
    // pub old_title: String,
    /*
    #[searchable(weight = "C")]
    pub commented_out: String,
    */
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (_, fields) = parse_model_search_config(content_comments).unwrap();
    assert_eq!(fields, vec![("body".to_string(), 'B')]);

    // `#[searchable_fields]` is not a struct-level `#[searchable]`.
    let content_collision = r#"
#[autumn_web::model(table = "test_search_records")]
#[searchable_fields]
pub struct SearchRecord {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}
"#;
    let (_, fields) = parse_model_search_config(content_collision).unwrap();
    assert_eq!(fields, vec![("title".to_string(), 'A')]);
}

#[test]
fn test_singularize_ses_words() {
    assert_eq!(singularize("cases"), "case");
    assert_eq!(singularize("databases"), "database");
    assert_eq!(singularize("phases"), "phase");
    assert_eq!(singularize("uses"), "use");
    assert_eq!(singularize("statuses"), "status");
    assert_eq!(singularize("aliases"), "alias");
    assert_eq!(singularize("buses"), "bus");
}

#[test]
fn test_singularize_irregular_plurals() {
    assert_eq!(singularize("people"), "person");
    assert_eq!(singularize("salespeople"), "salesperson");
    assert_eq!(singularize("children"), "child");
    assert_eq!(singularize("supermen"), "superman");
    assert_eq!(singularize("women"), "woman");
}

#[test]
fn test_parse_model_search_config_helper_structs() {
    let content = r#"
pub struct HelperOne {
    pub a: i32,
}

#[autumn_web::model(table = "pages")]
#[searchable(language = "english")]
pub struct Page {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}

pub struct HelperTwo {
    #[searchable(weight = "B")]
    pub b: String,
}
"#;
    let (lang, fields) = parse_model_search_config(content).unwrap();
    assert_eq!(lang, "english");
    assert_eq!(fields, vec![("title".to_string(), 'A')]);
}

#[test]
fn test_detect_migration_shape_to_tables() {
    // Tables starting with "To" should match FTS
    match detect_migration_shape("AddSearchToTodos") {
        MigrationShape::AddSearch { table } => assert_eq!(table, "todos"),
        other => panic!("expected AddSearch, got {other:?}"),
    }
    match detect_migration_shape("AddSearchToTopics") {
        MigrationShape::AddSearch { table } => assert_eq!(table, "topics"),
        other => panic!("expected AddSearch, got {other:?}"),
    }
    // Normal column additions starting with AddSearch should fall through to AddColumns
    match detect_migration_shape("AddSearchTokenToPosts") {
        MigrationShape::AddColumns { table } => assert_eq!(table, "posts"),
        other => panic!("expected AddColumns, got {other:?}"),
    }
}

#[test]
fn test_singularize_movies_and_series() {
    assert_eq!(singularize("movies"), "movie");
    assert_eq!(singularize("series"), "series");
    assert_eq!(singularize("cookies"), "cookie");
    assert_eq!(singularize("zombies"), "zombie");
}

#[test]
fn test_detect_migration_shape_internal_to() {
    match detect_migration_shape("AddSearchToTopToBottoms") {
        MigrationShape::AddSearch { table } => assert_eq!(table, "top_to_bottoms"),
        other => panic!("expected AddSearch, got {other:?}"),
    }
    match detect_migration_shape("AddSearchToToDoItems") {
        MigrationShape::AddSearch { table } => assert_eq!(table, "to_do_items"),
        other => panic!("expected AddSearch, got {other:?}"),
    }
}

#[test]
fn test_parse_model_search_config_raw_identifiers() {
    let content = r#"
#[autumn_web::model(table = "items")]
pub struct Item {
    #[id]
    pub id: i64,
    #[searchable]
    pub r#type: String,
    #[searchable(weight = "B")]
    pub r#match: String,
}
"#;
    let (lang, fields) = parse_model_search_config(content).unwrap();
    assert_eq!(lang, "simple");
    assert_eq!(
        fields,
        vec![("type".to_string(), 'D'), ("match".to_string(), 'B')]
    );
}

#[test]
fn test_parse_model_search_config_reverse_lookup() {
    // A helper struct before the model has its own #[searchable(language = ...)]; the model
    // uses the nearest attribute (reverse scan), not the earlier one.
    let content = r#"
#[searchable(language = "french")]
pub struct HelperOne {
    pub a: i32,
}

#[autumn_web::model(table = "pages")]
#[searchable(language = "english")]
pub struct Page {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}
"#;
    let (lang, fields) = parse_model_search_config(content).unwrap();
    assert_eq!(lang, "english");
    assert_eq!(fields, vec![("title".to_string(), 'A')]);
}

#[test]
fn test_strip_comments_in_string_literals() {
    let content = r#"
        let url = "https://example.com/api"; // this is a comment
        /* block comment */
        let regex = r"//[a-z]+";
        "#;
    let stripped = strip_comments(content);
    assert!(stripped.contains("https://example.com/api"));
    assert!(!stripped.contains("this is a comment"));
    assert!(!stripped.contains("block comment"));
}

#[test]
fn test_parse_model_search_config_for_table_multi() {
    let content = r#"
#[autumn_web::model(table = "posts")]
#[searchable(language = "english")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}

#[autumn_web::model(table = "comments")]
#[searchable(language = "spanish")]
pub struct Comment {
    #[id]
    pub id: i64,
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (post_lang, post_fields) = parse_model_search_config_for_table(content, "posts").unwrap();
    assert_eq!(post_lang, "english");
    assert_eq!(post_fields, vec![("title".to_string(), 'A')]);

    let (comment_lang, comment_fields) =
        parse_model_search_config_for_table(content, "comments").unwrap();
    assert_eq!(comment_lang, "spanish");
    assert_eq!(comment_fields, vec![("body".to_string(), 'B')]);
}

#[test]
fn test_strip_comments_raw_strings() {
    let content = r###"
        let r1 = r#"quote " inside raw"#;
        let r2 = r##"// not comment inside raw block"##;
        let r3 = r#"/* not block comment */"#;
        "###;
    let stripped = strip_comments(content);
    assert!(stripped.contains("r#\"quote \" inside raw\"#"));
    assert!(stripped.contains("r##\"// not comment inside raw block\"##"));
    assert!(stripped.contains("r#\"/* not block comment */\"#"));
}

#[test]
fn test_parse_model_search_config_spacing_insensitivity() {
    let content_spacing = r#"
#[autumn_web::model( table  =   "posts" )]
#[searchable(language = "english")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}
"#;
    let (lang, fields) = parse_model_search_config_for_table(content_spacing, "posts").unwrap();
    assert_eq!(lang, "english");
    assert_eq!(fields, vec![("title".to_string(), 'A')]);
}

#[test]
fn test_parse_model_search_config_pascal_fallback() {
    let content = r#"
#[autumn_web::model]
#[searchable(language = "english")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}

#[autumn_web::model]
#[searchable(language = "spanish")]
pub struct Comment {
    #[id]
    pub id: i64,
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (lang, fields) = parse_model_search_config_for_table(content, "comments").unwrap();
    assert_eq!(lang, "spanish");
    assert_eq!(fields, vec![("body".to_string(), 'B')]);
}

#[test]
fn test_singularize_specimens_and_gentlemen() {
    assert_eq!(singularize("specimens"), "specimen");
    assert_eq!(singularize("regimens"), "regimen");
    assert_eq!(singularize("gentlemen"), "gentleman");
    assert_eq!(singularize("firemen"), "fireman");
}

#[test]
fn test_singularize_ses_trailing_e() {
    assert_eq!(singularize("houses"), "house");
    assert_eq!(singularize("phrases"), "phrase");
    assert_eq!(singularize("guesses"), "guess");
    assert_eq!(singularize("lenses"), "lens");
    assert_eq!(singularize("databases"), "database");
    assert_eq!(singularize("cases"), "case");
}

#[test]
fn test_parse_model_search_config_raw_string_table_attr() {
    let content_raw_table = r##"
#[autumn_web::model(table = r#"raw_posts"#)]
#[searchable(language = "english")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}
"##;
    let (lang, fields) =
        parse_model_search_config_for_table(content_raw_table, "raw_posts").unwrap();
    assert_eq!(lang, "english");
    assert_eq!(fields, vec![("title".to_string(), 'A')]);
}

#[test]
fn test_parse_model_search_config_braces_in_attributes() {
    let content_braces = r#"
#[autumn_web::model(table = "posts")]
#[searchable(language = "english")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    #[validate(custom = "foo } bar")]
    pub title: String,
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_braces, "posts").unwrap();
    assert_eq!(
        fields,
        vec![("title".to_string(), 'A'), ("body".to_string(), 'B')]
    );
}

#[test]
fn test_parse_model_search_config_invalid_weight_fallback() {
    let content_invalid_weight = r#"
#[autumn_web::model(table = "posts")]
#[searchable(language = "english")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "Z")]
    pub title: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_invalid_weight, "posts").unwrap();
    assert_eq!(fields, vec![("title".to_string(), 'D')]);
}

#[test]
fn test_singularize_singular_table_names_ending_in_s() {
    assert_eq!(singularize("news"), "news");
    assert_eq!(singularize("status"), "status");
    assert_eq!(singularize("alias"), "alias");
    assert_eq!(singularize("bus"), "bus");
    assert_eq!(singularize("lens"), "lens");
    assert_eq!(singularize("virus"), "virus");
    assert_eq!(singularize("canvas"), "canvas");
    assert_eq!(singularize("addresses"), "address");
    assert_eq!(singularize("address"), "address");
}

#[test]
fn test_parse_model_search_config_diesel_column_name() {
    let content_diesel = r##"
#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    #[diesel(column_name = "headline")]
    pub title: String,
    #[diesel(column_name = r#"content_body"#)]
    #[searchable(weight = "B")]
    pub body: String,
}
"##;
    let (_, fields) = parse_model_search_config_for_table(content_diesel, "posts").unwrap();
    assert_eq!(
        fields,
        vec![
            ("headline".to_string(), 'A'),
            ("content_body".to_string(), 'B')
        ]
    );
}

#[test]
fn test_strip_comments_nested_block() {
    let content = "pub /* outer /* inner */ still outer */ struct Post {}";
    let stripped = strip_comments(content);
    assert_eq!(stripped.trim(), "pub   struct Post {}");
}

#[test]
fn test_strip_comments_token_boundary() {
    let content = "pub/*comment*/struct Post";
    let stripped = strip_comments(content);
    assert_eq!(stripped.trim(), "pub struct Post");
}

#[test]
fn test_parse_model_search_config_strict_fallback() {
    let content_multi = r#"
#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable]
    pub title: String,
}

#[autumn_web::model(table = "comments")]
pub struct Comment {
    #[id]
    pub id: i64,
    #[searchable]
    pub body: String,
}
"#;
    // Non-existent table should return None instead of falling back to the first struct (Post)
    assert!(parse_model_search_config_for_table(content_multi, "users").is_none());

    let (_, posts_fields) = parse_model_search_config_for_table(content_multi, "posts").unwrap();
    assert_eq!(posts_fields[0].0, "title");

    let (_, comments_fields) =
        parse_model_search_config_for_table(content_multi, "comments").unwrap();
    assert_eq!(comments_fields[0].0, "body");
}

#[test]
fn test_extract_diesel_column_name_identifier() {
    let content_diesel = r#"
#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    #[diesel(column_name = headline)]
    pub title: String,
    #[diesel(column_name = content_body)]
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_diesel, "posts").unwrap();
    assert_eq!(
        fields,
        vec![
            ("headline".to_string(), 'A'),
            ("content_body".to_string(), 'B')
        ]
    );
}

#[test]
fn test_singularize_greek_origin_nouns() {
    assert_eq!(singularize("analyses"), "analysis");
    assert_eq!(singularize("crises"), "crisis");
    assert_eq!(singularize("diagnoses"), "diagnosis");
    assert_eq!(singularize("neuroses"), "neurosis");
    assert_eq!(singularize("bases"), "basis");
    assert_eq!(singularize("oases"), "oasis");

    // English-origin standard plurals ending in ases/ises
    assert_eq!(singularize("databases"), "database");
    assert_eq!(singularize("phases"), "phase");
    assert_eq!(singularize("premises"), "premise");
}

#[test]
fn test_extract_diesel_column_name_raw_identifier() {
    let content_diesel = r#"
#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    #[diesel(column_name = r#headline)]
    pub title: String,
    #[diesel(column_name = r#content_body)]
    #[searchable(weight = "B")]
    pub body: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_diesel, "posts").unwrap();
    assert_eq!(
        fields,
        vec![
            ("headline".to_string(), 'A'),
            ("content_body".to_string(), 'B')
        ]
    );
}

#[test]
fn test_parse_model_search_config_model_helper_collision() {
    let content_collision = r#"
#[model_helper(table = "posts")]
pub struct Helper {}

#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable]
    pub title: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_collision, "posts").unwrap();
    assert_eq!(fields[0].0, "title");
}

#[test]
fn test_parse_model_search_config_multiline_attributes() {
    let content_diesel = r#"
#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    #[diesel(
        sql_type = Text,
        column_name = "headline"
    )]
    pub title: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_diesel, "posts").unwrap();
    assert_eq!(fields, vec![("headline".to_string(), 'A')]);
}

#[test]
fn test_parse_model_search_config_preceding_comma_in_attribute() {
    let content_diesel = r#"
#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[diesel(sql_type = Text, column_name = headline)]
    #[searchable(weight = "A")]
    pub title: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_diesel, "posts").unwrap();
    assert_eq!(fields, vec![("headline".to_string(), 'A')]);
}

#[test]
fn test_parse_model_search_config_multiple_preceding_attributes() {
    let content_diesel = r#"
#[autumn_web::model(table = "posts")]
pub struct Post {
    #[id]
    pub id: i64,
    #[diesel(sql_type = Text)]
    #[diesel(column_name = headline)]
    #[searchable(weight = "A")]
    pub title: String,
}
"#;
    let (_, fields) = parse_model_search_config_for_table(content_diesel, "posts").unwrap();
    assert_eq!(fields, vec![("headline".to_string(), 'A')]);
}

#[test]
fn test_add_search_up_sql_quotes_columns() {
    let sql = add_search_up_sql_for(
        DatabaseBackend::Postgres,
        "posts",
        "english",
        &[("title".to_string(), 'A'), ("body".to_string(), 'B')],
    )
    .expect("postgres search DDL never errors");
    assert!(sql.contains("coalesce(\"title\"::text, '')"));
    assert!(sql.contains("coalesce(\"body\"::text, '')"));
}

#[test]
fn test_add_search_up_sql_sqlite_emits_fts5_external_content_and_triggers() {
    // The SQLite arm emits an external-content FTS5 table over SEARCH_FIELDS, maintenance
    // triggers and a backfill rebuild, and no Postgres tsvector/GIN DDL (#1910).
    let up = add_search_up_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        "english",
        &[("title".to_string(), 'A'), ("body".to_string(), 'B')],
    )
    .expect("valid searchable columns generate FTS5 DDL");
    assert!(
        up.contains(
            "CREATE VIRTUAL TABLE \"posts__fts\" USING fts5(\"title\", \"body\", \
                 content='posts', content_rowid='id', tokenize='unicode61');"
        ),
        "up: {up}"
    );
    // Insert trigger writes the new row into the index.
    assert!(
        up.contains(
            "INSERT INTO \"posts__fts\"(rowid, \"title\", \"body\") \
                 VALUES (new.id, new.\"title\", new.\"body\");"
        ),
        "up: {up}"
    );
    // Delete trigger tombstones the old row via the external-content 'delete'
    // command.
    assert!(
        up.contains(
            "INSERT INTO \"posts__fts\"(\"posts__fts\", rowid, \"title\", \"body\") \
                 VALUES('delete', old.id, old.\"title\", old.\"body\");"
        ),
        "up: {up}"
    );
    // Update trigger does both (delete-then-insert).
    assert!(up.contains("CREATE TRIGGER \"posts__fts_au\""), "up: {up}");
    assert!(
        up.contains("INSERT INTO \"posts__fts\"(\"posts__fts\") VALUES('rebuild');"),
        "up: {up}"
    );
    for leak in ["tsvector", "to_tsvector", "USING gin", "search_vector"] {
        assert!(!up.contains(leak), "SQLite up leaked `{leak}`: {up}");
    }

    // down.sql drops the three triggers then the FTS table.
    let down = add_search_down_sql_for(DatabaseBackend::Sqlite, "posts");
    for trig in ["posts__fts_au", "posts__fts_ad", "posts__fts_ai"] {
        assert!(
            down.contains(&format!("DROP TRIGGER IF EXISTS \"{trig}\";")),
            "down: {down}"
        );
    }
    assert!(
        down.contains("DROP TABLE IF EXISTS \"posts__fts\";"),
        "down: {down}"
    );
}

#[test]
fn test_add_search_up_sql_sqlite_rejects_fts5_reserved_column_names() {
    // FTS5 reserves `rowid`/`rank` and forbids a column named like the `<table>__fts` table.
    // Such a field is rejected at generate time rather than at `autumn migrate`,
    // case-insensitively and even when quoted (#1910, #1614).
    for reserved in ["rowid", "rank", "RANK", "RowId", "posts__fts"] {
        let err = add_search_up_sql_for(
            DatabaseBackend::Sqlite,
            "posts",
            "english",
            &[("title".to_string(), 'A'), (reserved.to_string(), 'B')],
        )
        .expect_err(&format!("reserved column `{reserved}` must be rejected"));
        let msg = err.to_string();
        assert!(
            msg.contains(reserved) && msg.contains("FTS5-reserved"),
            "message must name the offending field `{reserved}` and the reason: {msg}"
        );
        assert!(
            msg.contains("Rename the field") && msg.contains("#[searchable]"),
            "message must be actionable (rename / drop #[searchable]): {msg}"
        );
    }

    // A normal searchable field still generates the FTS5 DDL (guard is not a
    // blanket rejection), and Postgres never sees this reservation.
    let up = add_search_up_sql_for(
        DatabaseBackend::Sqlite,
        "posts",
        "english",
        &[("rank_note".to_string(), 'A'), ("body".to_string(), 'B')],
    )
    .expect("non-reserved columns (even `rank_note`) still generate FTS5 DDL");
    assert!(
        up.contains("CREATE VIRTUAL TABLE \"posts__fts\" USING fts5(\"rank_note\", \"body\", "),
        "up: {up}"
    );
    // The Postgres arm indexes a field literally named `rank` with no error —
    // the reservation is FTS5-only and must not weaken the pg path.
    let pg = add_search_up_sql_for(
        DatabaseBackend::Postgres,
        "posts",
        "english",
        &[("rank".to_string(), 'A')],
    )
    .expect("postgres search DDL never errors on a `rank` column");
    assert!(pg.contains("coalesce(\"rank\"::text, '')"), "pg: {pg}");
}

#[test]
fn test_singularize_ves_plurals() {
    assert_eq!(singularize("wolves"), "wolf");
    assert_eq!(singularize("leaves"), "leaf");
    assert_eq!(singularize("shelves"), "shelf");
    assert_eq!(singularize("lives"), "life");
    assert_eq!(singularize("hives"), "hive");
    assert_eq!(singularize("knives"), "knife");
    assert_eq!(singularize("wives"), "wife");
    assert_eq!(singularize("archives"), "archive");
    assert_eq!(singularize("midwives"), "midwife");
    assert_eq!(singularize("penknives"), "penknife");
}

#[test]
fn test_add_search_up_sql_sanitizes_language() {
    let sql = add_search_up_sql_for(
        DatabaseBackend::Postgres,
        "posts",
        "english'; DROP TABLE posts;--",
        &[("title".to_string(), 'A')],
    )
    .expect("postgres search DDL never errors");
    assert!(sql.contains("to_tsvector('englishDROPTABLEposts'::regconfig"));

    let sql_qualified = add_search_up_sql_for(
        DatabaseBackend::Postgres,
        "posts",
        "pg_catalog.english",
        &[("title".to_string(), 'A')],
    )
    .expect("postgres search DDL never errors");
    assert!(sql_qualified.contains("to_tsvector('pg_catalog.english'::regconfig"));
}

#[test]
fn test_parse_model_search_config_for_table_doc_comment_struct() {
    let content = r#"
#[autumn_web::model(table = "posts")]
#[doc = "This is a struct definition inside doc comment"]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
}
"#;
    let (lang, fields) = parse_model_search_config_for_table(content, "posts").unwrap();
    assert_eq!(lang, "simple");
    assert_eq!(fields, vec![("title".to_string(), 'A')]);
}

#[test]
fn test_parse_model_search_config_for_table_prior_model_language_scoping() {
    let content = r#"
#[autumn_web::model(table = "posts")]
#[searchable(language = "english")]
pub struct Post {
    #[id]
    pub id: i64,
    #[searchable]
    pub title: String,
}

#[autumn_web::model(table = "comments")]
pub struct Comment {
    #[id]
    pub id: i64,
    #[searchable]
    pub body: String,
}
"#;
    // Comments struct does not have struct-level #[searchable(language = "english")],
    // so it should fallback to "simple" and NOT inherit "english" from Post.
    let (lang, fields) = parse_model_search_config_for_table(content, "comments").unwrap();
    assert_eq!(lang, "simple");
    assert_eq!(fields, vec![("body".to_string(), 'D')]);
}

#[test]
fn ensure_feature_comment_mentions_feature_still_adds_it() {
    // A comment on the dep line that *mentions* the feature name must not fool
    // the idempotency check into skipping the actual feature insertion.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = { version = \"0.6\" } # add \"inbound-mailgun\" later\n";
    let updated = ensure_autumn_web_feature(cargo, "inbound-mailgun");
    assert!(
        updated.contains("features"),
        "feature must actually be added: {updated}"
    );
    // The feature must appear in the dep value, not just in the comment.
    let dep_line = updated
        .lines()
        .find(|l| l.contains("autumn-web"))
        .unwrap_or("");
    let code_part = dep_line.split_once('#').map_or(dep_line, |(b, _)| b);
    assert!(
        code_part.contains("\"inbound-mailgun\""),
        "feature must be present in the code portion of the dep line: {dep_line}"
    );
}

// ── ensure_dev_dependency_test_support (issue #1023) ───────────────────

#[test]
fn dev_dependency_test_support_inserts_into_existing_section() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n\n[dev-dependencies]\ntokio = { version = \"1\", features = [\"rt\", \"macros\"] }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { version = \"0.6\", features = [\"test-support\"] }"),
        "must add a dev-dependency autumn-web entry with test-support: {updated}"
    );
    // The original tokio dev-dependency must survive untouched.
    assert!(updated.contains("tokio = { version = \"1\""));
    // The production dependency must be untouched (no test-support there).
    let deps_section = updated.split("[dev-dependencies]").next().unwrap();
    assert!(!deps_section.contains("test-support"));
}

#[test]
fn dev_dependency_test_support_is_idempotent() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio = \"1\"\n";
    let once = ensure_dev_dependency_test_support(cargo, "0.6");
    let twice = ensure_dev_dependency_test_support(&once, "0.6");
    assert_eq!(once, twice, "a second call must be a no-op");
}

#[test]
fn dev_dependency_test_support_adds_feature_to_existing_dev_entry() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\nautumn-web = { version = \"0.6\" }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("\"test-support\""),
        "must add test-support to the existing dev-dependency entry: {updated}"
    );
    // Must not duplicate the autumn-web line.
    assert_eq!(
        updated.matches("autumn-web").count(),
        1,
        "must not duplicate the autumn-web dev-dependency: {updated}"
    );
}

#[test]
fn dev_dependency_test_support_rewrites_single_quoted_plain_version() {
    // A single-quoted `autumn-web = '0.6'` dev-dependency gets test-support added, not treated
    // as absent and duplicated (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\nautumn-web = '0.6'\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert_eq!(
        updated.matches("autumn-web").count(),
        1,
        "must rewrite the existing single-quoted autumn-web dep in place, not duplicate it: {updated}"
    );
    assert!(
        updated.contains("\"test-support\""),
        "must add test-support to the single-quoted dev entry: {updated}"
    );
}

#[test]
fn dev_dependency_test_support_creates_section_when_absent() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(updated.contains("[dev-dependencies]"));
    assert!(updated.contains("\"test-support\""));
}

#[test]
fn dev_dependency_test_support_handles_dotted_key_form() {
    // `autumn-web.workspace = true` gets a separate `autumn-web.features = [...]` line, as
    // `patch_dotted_dep` writes, so the generated smoke test compiles (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\nautumn-web.workspace = true\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("\"test-support\""),
        "must add test-support to a dotted-key autumn-web entry: {updated}"
    );
    assert!(
        updated.contains("autumn-web.features"),
        "must use the dotted key form: {updated}"
    );
    assert!(updated.contains("autumn-web.workspace = true"));
}

#[test]
fn dev_dependency_test_support_handles_subtable_form() {
    // A `[dev-dependencies.autumn-web]` subtable is recognized, not duplicated as a second
    // `autumn-web = {...}` key (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies.autumn-web]\nversion = \"0.6\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("test-support"),
        "must add test-support to a subtable autumn-web entry: {updated}"
    );
    assert_eq!(
        updated.matches("autumn-web").count(),
        1,
        "must not insert a duplicate autumn-web entry: {updated}"
    );
}

#[test]
fn dev_dependency_test_support_reuses_shared_feature_logic() {
    // The dev-dependencies path reuses `ensure_autumn_web_feature_status_in_section`, so it
    // handles every declaration shape `[dependencies]` does.
    let (via_shared, found) = ensure_autumn_web_feature_status_in_section(
        "[package]\nname=\"x\"\n\n[dev-dependencies]\nautumn-web = \"0.6\"\n",
        "test-support",
        "dev-dependencies",
    );
    assert!(found);
    let via_public = ensure_dev_dependency_test_support(
        "[package]\nname=\"x\"\n\n[dev-dependencies]\nautumn-web = \"0.6\"\n",
        "0.6",
    );
    assert_eq!(via_shared, via_public);
}

#[test]
fn dev_dependency_test_support_mirrors_workspace_source() {
    // When `[dependencies]` inherits `autumn-web` from the workspace, a crates.io
    // dev-dependency makes Cargo refuse the manifest ("different source paths depending on the
    // build target"). The new entry mirrors `workspace = true` (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web.workspace = true\n\n[dev-dependencies]\ntokio = { version = \"1\" }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { workspace = true, features = [\"test-support\"] }"),
        "must mirror the workspace source instead of defaulting to a crates.io version: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_path_source() {
    // Same failure mode as the workspace case, but for a direct `path`
    // source (the pattern this monorepo's own `examples/*` projects use).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = { path = \"../autumn\" }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = \"../autumn\", features = [\"test-support\"] }"),
        "must mirror the path source instead of defaulting to a crates.io version: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_subtable_path_source() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies.autumn-web]\npath = \"../autumn\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = \"../autumn\", features = [\"test-support\"] }"),
        "must mirror a subtable-declared path source: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_falls_back_to_version_for_plain_crates_io_dep() {
    // Baseline: a plain crates.io version in `[dependencies]` must still
    // produce the pre-existing `version = ...` fallback.
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { version = \"0.6\", features = [\"test-support\"] }"),
        "must fall back to an explicit version when [dependencies] has no source keys: {updated}"
    );
}

#[test]
fn dev_dependency_test_support_mirrors_registry_with_version() {
    // `registry` alone does not pin a dependency the way `workspace`/`path`/`git` do; Cargo
    // still needs `version` beside it, so mirroring `registry` keeps `version` (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = { version = \"0.6\", registry = \"private\" }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
            updated.contains(
                "autumn-web = { version = \"0.6\", registry = \"private\", features = [\"test-support\"] }"
            ),
            "must mirror both version and registry together: {updated}"
        );
}

#[test]
fn dev_dependency_test_support_mirrors_dotted_registry_with_version() {
    // The dotted form can split `version` and `registry` across `autumn-web.<key>` lines. The
    // scan collects both instead of stopping at the first source key (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web.version = \"0.6\"\nautumn-web.registry = \"private\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    let dep_line = updated
        .lines()
        .find(|l| l.starts_with("autumn-web =") && l.contains("test-support"))
        .unwrap_or_else(|| panic!("no dev-dependency autumn-web line in: {updated}"));
    assert!(
        dep_line.contains("version = \"0.6\"") && dep_line.contains("registry = \"private\""),
        "must mirror both dotted version and registry together: {dep_line}"
    );
}

#[test]
fn dev_dependency_test_support_mirrors_aliased_path_source() {
    // A renamed dep `autumn_web = { package = "autumn-web", path = "../autumn-web" }` is detected.
    // Cargo unifies sources by package name, so the dev-dependency mirrors the path under the
    // unaliased `autumn-web` key (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web = { package = \"autumn-web\", path = \"../autumn\" }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = \"../autumn\", features = [\"test-support\"] }"),
        "must mirror the aliased dep's path source: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_aliased_path_source_odd_spacing() {
    // TOML allows any spacing around `=`, e.g. `package= "autumn-web"`; the alias is still
    // detected and its path source mirrored (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web = { package= \"autumn-web\", path = \"../autumn\" }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = \"../autumn\", features = [\"test-support\"] }"),
        "must mirror the aliased dep's path source despite odd spacing around package=: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_aliased_path_source_single_quoted() {
    // The single-quoted `package = 'autumn-web'` is valid TOML and is detected like the
    // double-quoted form (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web = { package = 'autumn-web', path = '../autumn' }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = '../autumn', features = [\"test-support\"] }"),
        "must mirror the aliased dep's single-quoted path source: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_single_quoted_version() {
    // A single-quoted `autumn-web = '0.5'` is mirrored like a double-quoted pin, not replaced
    // by the CLI's own version (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = '0.5'\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { version = '0.5', features = [\"test-support\"] }"),
        "must mirror the existing single-quoted pinned version, not the CLI's: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_existing_pinned_version_not_cli_version() {
    // The dev-dependency mirrors the version `[dependencies]` pins, not the CLI's own version:
    // if the two requirements do not overlap, Cargo fails with "failed to select a version"
    // (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.5\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { version = \"0.5\", features = [\"test-support\"] }"),
        "must mirror the existing pinned version, not the CLI's: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_version_from_inline_table() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = { version = \"0.5\" }\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { version = \"0.5\", features = [\"test-support\"] }"),
        "must mirror the existing pinned version from an inline table: {updated}"
    );
}

#[test]
fn dev_dependency_test_support_mirrors_aliased_subtable_path_source() {
    // The subtable alias form (`[dependencies.autumn_web]` with `package = "autumn-web"`) is
    // detected too, so the dev-dependency mirrors its real source (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies.autumn_web]\npackage = \"autumn-web\"\npath = \"../autumn\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = \"../autumn\", features = [\"test-support\"] }"),
        "must mirror the aliased subtable's path source: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_dotted_aliased_path_source() {
    // The dotted alias form, `autumn_web.package = "autumn-web"` plus `autumn_web.path = ...`
    // on separate lines, is detected too; two paths for one package name would conflict
    // (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web.package = \"autumn-web\"\nautumn_web.path = \"../autumn\"\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = \"../autumn\", features = [\"test-support\"] }"),
        "must mirror the dotted-aliased dep's path source: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

#[test]
fn dev_dependency_test_support_mirrors_dotted_aliased_path_source_single_quoted() {
    // The dotted alias form also accepts a single-quoted package value (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn_web.package = 'autumn-web'\nautumn_web.path = '../autumn'\n";
    let updated = ensure_dev_dependency_test_support(cargo, "0.6");
    assert!(
        updated.contains("autumn-web = { path = '../autumn', features = [\"test-support\"] }"),
        "must mirror the single-quoted dotted-aliased dep's path source: {updated}"
    );
    assert!(!updated.contains("version = \"0.6\""));
}

// ── ensure_dev_dependency_tokio_test_features (issue #1023) ────────────

#[test]
fn tokio_test_features_inserts_when_dev_dependencies_absent() {
    // A project with no `tokio` dev-dependency gets one with `rt`/`macros`.
    // `cargo test --tests` compiles `#[ignore]`d tests too, so without it the generated
    // `#[tokio::test]` breaks the project's test build (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.6\"\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    assert!(
        updated.contains("tokio = { version = \"1\", features = [\"rt\", \"macros\"] }"),
        "must insert a tokio dev-dependency with rt and macros: {updated}"
    );
}

#[test]
fn tokio_test_features_inserts_when_dev_dependencies_section_exists_without_tokio() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\nautumn-web = { version = \"0.6\" }\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    assert!(
        updated.contains("tokio = { version = \"1\", features = [\"rt\", \"macros\"] }"),
        "must insert tokio into the existing dev-dependencies section: {updated}"
    );
    assert!(updated.contains("autumn-web"));
}

#[test]
fn tokio_test_features_adds_missing_features_to_existing_tokio() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio = { version = \"1\" }\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    let dep_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio"))
        .unwrap_or_else(|| panic!("no tokio line in: {updated}"));
    assert!(
        dep_line.contains("\"rt\"") && dep_line.contains("\"macros\""),
        "must add both missing features to the existing tokio entry: {dep_line}"
    );
    assert_eq!(
        updated.matches("tokio").count(),
        1,
        "must not duplicate the tokio dev-dependency: {updated}"
    );
}

#[test]
fn tokio_test_features_adds_only_the_missing_feature() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio = { version = \"1\", features = [\"macros\"] }\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    let dep_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio"))
        .unwrap_or_else(|| panic!("no tokio line in: {updated}"));
    assert!(dep_line.contains("\"rt\"") && dep_line.contains("\"macros\""));
    assert_eq!(
        dep_line.matches("\"macros\"").count(),
        1,
        "must not duplicate an already-present feature: {dep_line}"
    );
}

#[test]
fn tokio_test_features_is_idempotent() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio = { version = \"1\", features = [\"rt\", \"macros\"] }\n";
    let once = ensure_dev_dependency_tokio_test_features(cargo);
    let twice = ensure_dev_dependency_tokio_test_features(&once);
    assert_eq!(once, twice, "a second call must be a no-op");
}

#[test]
fn tokio_test_features_handles_dotted_key_form() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio.version = \"1\"\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    let features_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio.features"))
        .unwrap_or_else(|| panic!("no tokio.features line in: {updated}"));
    assert!(features_line.contains("\"rt\"") && features_line.contains("\"macros\""));
}

#[test]
fn tokio_test_features_dotted_form_not_shadowed_by_prefixed_dep() {
    // A later `tokio-util` entry containing `"rt"` must not count as `tokio` already having the
    // feature: the idempotency check matches the exact dep name, not a prefix (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio.version = \"1\"\ntokio-util = { features = [\"rt\"] }\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    let features_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio.features"))
        .unwrap_or_else(|| panic!("no tokio.features line in: {updated}"));
    assert!(
        features_line.contains("\"rt\"") && features_line.contains("\"macros\""),
        "the real tokio dep must get both features despite the tokio-util decoy: {features_line}"
    );
}

#[test]
fn tokio_test_features_not_spliced_into_trailing_comment() {
    // A trailing `# features = []` comment must not receive the feature; it goes into the real
    // dependency value (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio = { version = \"1\" } # features = []\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    let tokio_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio"))
        .unwrap_or_else(|| panic!("no tokio line in: {updated}"));
    let code = tokio_line.split_once('#').map_or(tokio_line, |(c, _)| c);
    assert!(
        code.contains("\"rt\"") && code.contains("\"macros\""),
        "features must be added to the real dependency value, not the trailing comment: {tokio_line}"
    );
}

#[test]
fn tokio_test_features_rewrites_single_quoted_plain_version() {
    // A single-quoted `tokio = '1'` is rewritten, not treated as absent; a second `tokio` key
    // makes Cargo reject the manifest (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies]\ntokio = '1'\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    assert_eq!(
        updated.matches("tokio").count(),
        1,
        "must rewrite the existing single-quoted tokio dep in place, not duplicate it: {updated}"
    );
    let tokio_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio"))
        .unwrap_or_else(|| panic!("no tokio line in: {updated}"));
    assert!(
        tokio_line.contains("\"rt\"") && tokio_line.contains("\"macros\""),
        "must add both features to the single-quoted tokio dep: {tokio_line}"
    );
}

#[test]
fn tokio_test_features_handles_subtable_form() {
    let cargo = "[package]\nname=\"x\"\n\n[dev-dependencies.tokio]\nversion = \"1\"\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    assert!(
        updated.contains("\"rt\"") && updated.contains("\"macros\""),
        "must add both features to a subtable tokio entry: {updated}"
    );
    assert_eq!(
        updated.matches("tokio").count(),
        1,
        "must not insert a duplicate tokio entry: {updated}"
    );
}

#[test]
fn tokio_test_features_mirrors_path_source() {
    // A tokio sourced from a path, workspace or git override is mirrored too: a crates.io
    // `version = "1"` dev entry makes Cargo reject the manifest with "different source paths
    // depending on the build target" (#1023).
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\ntokio = { path = \"../fake-tokio\" }\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    let tokio_dev_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio") && l.contains("rt"))
        .unwrap_or_else(|| panic!("no tokio dev-dependency line in: {updated}"));
    assert!(
        tokio_dev_line.contains("path = \"../fake-tokio\""),
        "must mirror the path source instead of defaulting to a crates.io version: {tokio_dev_line}"
    );
    assert!(!tokio_dev_line.contains("version"));
}

#[test]
fn tokio_test_features_falls_back_to_version_for_plain_crates_io_dep() {
    let cargo = "[package]\nname=\"x\"\n\n[dependencies]\ntokio = \"1\"\n";
    let updated = ensure_dev_dependency_tokio_test_features(cargo);
    let tokio_dev_line = updated
        .lines()
        .find(|l| l.trim_start().starts_with("tokio") && l.contains("rt"))
        .unwrap_or_else(|| panic!("no tokio dev-dependency line in: {updated}"));
    assert!(
        tokio_dev_line.contains("version = \"1\""),
        "must fall back to an explicit version when [dependencies] has no source keys: {tokio_dev_line}"
    );
}

// ── IdType-aware variants (issue #1400) ────────────────────────────────

#[test]
fn schema_table_block_bigserial_is_byte_equal_to_old_default() {
    // BigSerial must produce exactly the old hardcoded schema block.
    let fs = fields(&["title:String"]);
    let block = schema_table_block_with_id("posts", &fs, IdType::BigSerial);
    let expected = "diesel::table! {\n\
            \x20   posts (id) {\n\
            \x20       id -> Int8,\n\
            \x20       title -> Text,\n\
            \x20       created_at -> Timestamp,\n\
            \x20   }\n\
            }\n";
    assert_eq!(
        block, expected,
        "BigSerial schema block must match the old default byte-for-byte"
    );
}

#[test]
fn schema_table_block_uuid_emits_uuid_type() {
    let fs = fields(&["title:String"]);
    let block = schema_table_block_with_id("posts", &fs, IdType::Uuid);
    assert!(
        block.contains("id -> Uuid,"),
        "Uuid id_type must emit 'id -> Uuid,'"
    );
    assert!(!block.contains("Int8"), "Uuid block must not contain Int8");
}

#[test]
fn create_table_sql_bigserial_is_byte_equal_to_old_default() {
    // BigSerial must emit BIGSERIAL with no UUID comment prepended.
    let fs = fields(&["title:String"]);
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fs,
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::BigSerial,
    );
    assert!(
        sql.starts_with("CREATE TABLE posts ("),
        "BigSerial migration must not prepend any comment: {sql}"
    );
    assert!(
        sql.contains("id BIGSERIAL PRIMARY KEY"),
        "BigSerial must emit BIGSERIAL"
    );
    assert!(
        !sql.contains("UUID"),
        "BigSerial migration must not mention UUID"
    );
}

#[test]
fn create_table_sql_uuid_emits_uuid_pk() {
    let fs = fields(&["title:String"]);
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &fs,
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::Uuid,
    );
    assert!(
        sql.contains("id UUID PRIMARY KEY DEFAULT gen_random_uuid()"),
        "Uuid must emit UUID PK with default"
    );
    assert!(
        !sql.contains("BIGSERIAL"),
        "Uuid migration must not contain BIGSERIAL"
    );
}

#[test]
fn create_table_sql_uuid_prepends_comment_with_uuidv7_path() {
    let sql = create_table_sql_with_metadata_and_id(
        "posts",
        &[],
        &BTreeSet::new(),
        &BTreeMap::new(),
        IdType::Uuid,
    );
    assert!(
        sql.contains("UUIDv7"),
        "Uuid migration must document the UUIDv7 upgrade path"
    );
}

#[test]
fn append_schema_table_with_id_bigserial_byte_equal_wrapper() {
    let fs = fields(&["title:String"]);
    let via_wrapper = append_schema_table("", "posts", &fs);
    let via_explicit = append_schema_table_with_id("", "posts", &fs, IdType::BigSerial);
    assert_eq!(via_wrapper, via_explicit);
}

#[test]
fn append_schema_table_with_id_uuid_contains_uuid_type() {
    let fs = fields(&["title:String"]);
    let schema = append_schema_table_with_id("", "posts", &fs, IdType::Uuid);
    assert!(schema.contains("id -> Uuid,"));
}

// ── `autumn destroy` inverse helpers (issue #1048) ─────────────────────
//
// Each inverse is tested for byte-identical round-tripping:
// `inverse(forward(base)) == base`.

#[test]
fn remove_mod_declaration_restores_empty_file() {
    let after_add = add_mod_declaration("", "post");
    assert_eq!(remove_mod_declaration(&after_add, "post"), "");
}

#[test]
fn remove_mod_declaration_restores_original_with_other_mods() {
    let base = "pub mod user;\n";
    let after_add = add_mod_declaration(base, "post");
    assert_eq!(remove_mod_declaration(&after_add, "post"), base);
}

#[test]
fn remove_mod_declaration_is_idempotent_when_absent() {
    let base = "pub mod user;\n";
    assert_eq!(remove_mod_declaration(base, "post"), base);
}

#[test]
fn remove_mod_declaration_leaves_private_mod_untouched() {
    // `add_mod_declaration` treats a bare `mod post;` as already-present and
    // never writes `pub mod post;` in that case — so destroy must not
    // remove a private `mod post;` it didn't add.
    let base = "mod post;\n";
    assert_eq!(remove_mod_declaration(base, "post"), base);
}

#[test]
fn remove_schema_table_restores_empty_file() {
    let f = fields(&["title:String"]);
    let block = append_schema_table("", "posts", &f);
    let after_add = block.clone();
    assert_eq!(remove_schema_table(&after_add, "posts", &block), "");
}

#[test]
fn remove_schema_table_restores_original_with_other_tables() {
    let f1 = fields(&["title:String"]);
    let f2 = fields(&["name:String"]);
    let base = append_schema_table("", "users", &f2);
    let block = append_schema_table("", "posts", &f1);
    let after_add = append_schema_table(&base, "posts", &f1);
    assert_eq!(remove_schema_table(&after_add, "posts", &block), base);
}

#[test]
fn remove_schema_table_is_idempotent_when_absent() {
    let f = fields(&["name:String"]);
    let base = append_schema_table("", "users", &f);
    let block = append_schema_table("", "posts", &f);
    assert_eq!(remove_schema_table(&base, "posts", &block), base);
}

#[test]
fn remove_schema_table_never_removes_a_pre_existing_table_with_different_columns() {
    // A hand-written `posts` table whose columns differ from this generator's output survives
    // `destroy`, even though the name matches.
    let hand_written = "diesel::table! {\n    posts (id) {\n        id -> BigInt,\n        \
                             body -> Text,\n    }\n}\n";
    let generated_block = append_schema_table("", "posts", &fields(&["title:String"]));
    assert_eq!(
        remove_schema_table(hand_written, "posts", &generated_block),
        hand_written,
        "pre-existing table with different columns must not be removed"
    );
}

#[test]
fn remove_routes_entries_restores_single_line_template_body() {
    // Mirrors the `autumn new` template's `.routes(routes![index, hello, hello_name])`.
    let base = "fn main() {\n    App::new()\n        .routes(routes![index, hello, hello_name])\n        .run()\n}\n";
    let appended = vec![
        "routes::posts::index".to_owned(),
        "routes::posts::show".to_owned(),
    ];
    let after_add = ensure_routes_entries(base, &appended);
    assert_ne!(
        after_add, base,
        "test setup: append must actually change the body"
    );
    let reverted = remove_routes_entries(&after_add, &appended);
    assert_eq!(reverted, base);
}

#[test]
fn remove_routes_entries_is_idempotent_when_absent() {
    let base = "fn main() {\n    App::new()\n        .routes(routes![index])\n        .run()\n}\n";
    let appended = vec!["routes::posts::index".to_owned()];
    assert_eq!(remove_routes_entries(base, &appended), base);
}

#[test]
fn remove_routes_entries_removes_present_entries_even_when_one_is_already_gone() {
    // The user may have hand-removed one of the resource's route entries. The rest are still
    // removed: their handler file is deleted regardless, so leaving them breaks `main.rs`.
    let appended = vec![
        "routes::posts::index".to_owned(),
        "routes::posts::show".to_owned(),
    ];
    // Simulate the user having already removed `show` by hand.
    let hand_edited = "fn main() {\n    App::new()\n        .routes(routes![index, routes::posts::index])\n        .run()\n}\n";
    let reverted = remove_routes_entries(hand_edited, &appended);
    assert_eq!(
        reverted,
        "fn main() {\n    App::new()\n        .routes(routes![index])\n        .run()\n}\n",
        "the still-present `index` entry must be removed even though `show` was \
             already gone: {reverted}"
    );
}

#[test]
fn remove_routes_entries_preserves_other_resources_multiline() {
    let base = "fn main() {\n    App::new()\n        .routes(routes![index])\n        .run()\n}\n";
    let comments_entries = vec![
        "routes::comments::index".to_owned(),
        "routes::comments::show".to_owned(),
    ];
    let after_comments = ensure_routes_entries(base, &comments_entries);
    let posts_entries = vec![
        "routes::posts::index".to_owned(),
        "routes::posts::show".to_owned(),
    ];
    let after_posts = ensure_routes_entries(&after_comments, &posts_entries);
    let reverted = remove_routes_entries(&after_posts, &posts_entries);
    // Comments entries must survive destroying posts.
    assert!(reverted.contains("routes::comments::index"));
    assert!(reverted.contains("routes::comments::show"));
    assert!(!reverted.contains("routes::posts::index"));
    assert!(!reverted.contains("routes::posts::show"));
}

#[test]
fn remove_routes_entries_not_confused_by_kept_entry_sharing_a_prefix() {
    // `routes::posts::index` is a textual PREFIX of the kept
    // `routes::posts::index_all` entry that appears earlier in the body.
    // A raw substring search for the removed entry would match inside
    // the kept one and misdetect the original single-line layout as
    // multi-line.
    let base = "fn main() {\n    App::new()\n        .routes(routes![index, routes::posts::index_all, routes::posts::index])\n        .run()\n}\n";
    let removed = vec!["routes::posts::index".to_owned()];
    let reverted = remove_routes_entries(base, &removed);
    assert_eq!(
        reverted,
        "fn main() {\n    App::new()\n        .routes(routes![index, routes::posts::index_all])\n        .run()\n}\n",
        "must restore the original single-line layout byte-identically, not collapse/reformat it"
    );
}

#[test]
fn remove_autumn_web_feature_collapses_to_bare_string() {
    let base = "[dependencies]\nautumn-web = \"0.6.0\"\n";
    let after_add = ensure_autumn_web_feature(base, "maud");
    assert_ne!(after_add, base);
    assert_eq!(remove_autumn_web_feature(&after_add, "maud"), base);
}

#[test]
fn remove_autumn_web_feature_keeps_other_features() {
    let base = "[dependencies]\nautumn-web = \"0.6.0\"\n";
    let with_maud = ensure_autumn_web_feature(base, "maud");
    let with_both = ensure_autumn_web_feature(&with_maud, "htmx");
    let reverted = remove_autumn_web_feature(&with_both, "htmx");
    assert_eq!(reverted, with_maud);
}

#[test]
fn remove_autumn_web_feature_preserves_keys_after_the_features_array() {
    // Keys after `features = [...]`, e.g. `default-features = false`, survive removing one
    // feature.
    let base = "[dependencies]\nautumn-web = { version = \"0.6.0\", features = [\"maud\", \"htmx\"], default-features = false }\n";
    let reverted = remove_autumn_web_feature(base, "htmx");
    assert_eq!(
        reverted,
        "[dependencies]\nautumn-web = { version = \"0.6.0\", features = [\"maud\"], default-features = false }\n",
        "trailing keys after the features array must survive: {reverted}"
    );
}

#[test]
fn remove_autumn_web_feature_handles_default_features_key_before_features() {
    // A plain `body.find("features")` would match inside `default-features` when that key comes
    // first and corrupt the rewritten line.
    let base = "[dependencies]\nautumn-web = { version = \"0.6.0\", default-features = false, features = [\"maud\", \"htmx\"] }\n";
    let reverted = remove_autumn_web_feature(base, "htmx");
    assert_eq!(
        reverted,
        "[dependencies]\nautumn-web = { version = \"0.6.0\", default-features = false, features = [\"maud\"] }\n",
        "must remove only the target feature, keeping default-features intact: {reverted}"
    );
}

#[test]
fn remove_autumn_web_feature_is_idempotent_when_absent() {
    let base = "[dependencies]\nautumn-web = \"0.6.0\"\n";
    assert_eq!(remove_autumn_web_feature(base, "maud"), base);
}

#[test]
fn remove_autumn_web_feature_reverts_dotted_key_form() {
    // `ensure_autumn_web_feature` can add a feature to a dotted-key declaration; destroy
    // removes it again.
    let base = "[dependencies]\nautumn-web.version = \"0.6.0\"\nautumn-web.features = [\"db\"]\n";
    let with_mail = ensure_autumn_web_feature(base, "mail");
    assert_ne!(with_mail, base);
    assert_eq!(remove_autumn_web_feature(&with_mail, "mail"), base);
}

#[test]
fn remove_autumn_web_feature_deletes_dotted_features_key_when_emptied() {
    let base = "[dependencies]\nautumn-web.version = \"0.6.0\"\nautumn-web.features = [\"mail\"]\n";
    let reverted = remove_autumn_web_feature(base, "mail");
    assert_eq!(
        reverted, "[dependencies]\nautumn-web.version = \"0.6.0\"\n",
        "an emptied dotted features key must be removed outright: {reverted}"
    );
}

#[test]
fn remove_autumn_web_feature_reverts_multiline_inline_table_form() {
    let base =
        "[dependencies]\nautumn-web = {\n    version = \"0.6.0\",\n    features = [\"db\"],\n}\n";
    let with_mail = ensure_autumn_web_feature(base, "mail");
    assert_ne!(with_mail, base);
    assert!(with_mail.contains("\"mail\""));
    let reverted = remove_autumn_web_feature(&with_mail, "mail");
    assert_eq!(
        reverted, base,
        "must remove only the added feature from the features line, restoring the \
             original multiline table: {reverted}"
    );
}

#[test]
fn remove_autumn_web_feature_reverts_subtable_form() {
    // `ensure_autumn_web_feature` adds to a `[dependencies.autumn-web]` subtable's `features`
    // key; destroy removes from it too.
    let base = "[dependencies.autumn-web]\nversion = \"0.6.0\"\nfeatures = [\"db\"]\n\n[dev-dependencies]\n";
    let with_mail = ensure_autumn_web_feature(base, "mail");
    assert_ne!(with_mail, base);
    assert_eq!(remove_autumn_web_feature(&with_mail, "mail"), base);
}

#[test]
fn remove_autumn_web_feature_deletes_subtable_features_key_when_emptied() {
    let base = "[dependencies.autumn-web]\nversion = \"0.6.0\"\nfeatures = [\"mail\"]\n";
    let reverted = remove_autumn_web_feature(base, "mail");
    assert_eq!(
        reverted, "[dependencies.autumn-web]\nversion = \"0.6.0\"\n",
        "an emptied subtable features key must be removed outright, leaving \
             `version` and the header untouched: {reverted}"
    );
}

#[test]
fn remove_autumn_web_feature_reverts_renamed_inline_alias() {
    // `ensure_autumn_web_feature_status_in_section` adds features to a rename like
    // `autumn_web = { package = "autumn-web", ... }`; destroy removes them from it too.
    let base = "[dependencies]\nautumn_web = { package = \"autumn-web\", version = \"0.6.0\" }\n";
    let with_mail = ensure_autumn_web_feature(base, "mail");
    assert_ne!(with_mail, base);
    assert!(with_mail.contains("autumn_web"));
    assert_eq!(remove_autumn_web_feature(&with_mail, "mail"), base);
}

#[test]
fn remove_autumn_web_feature_reverts_renamed_subtable_alias() {
    let base = "[dependencies.autumn_web]\npackage = \"autumn-web\"\nversion = \"0.6.0\"\nfeatures = [\"db\"]\n\n[dev-dependencies]\n";
    let with_mail = ensure_autumn_web_feature(base, "mail");
    assert_ne!(with_mail, base);
    assert_eq!(remove_autumn_web_feature(&with_mail, "mail"), base);
}

#[test]
fn remove_autumn_web_dev_dependency_feature_deletes_freshly_inserted_line() {
    let base = "[dev-dependencies]\ntokio = { version = \"1\", features = [\"rt\", \"macros\"] }\n";
    let after_add = ensure_dev_dependency_test_support(base, "0.6.0");
    assert_ne!(after_add, base);
    assert_eq!(
        remove_autumn_web_dev_dependency_feature(&after_add, "test-support"),
        base
    );
}

#[test]
fn remove_autumn_web_dev_dependency_feature_is_idempotent_when_absent() {
    let base = "[dev-dependencies]\ntokio = { version = \"1\" }\n";
    assert_eq!(
        remove_autumn_web_dev_dependency_feature(base, "test-support"),
        base
    );
}

#[test]
fn remove_main_mod_declarations_restores_original_with_no_leading_attributes() {
    // Mirrors `autumn new`'s template main.rs, which has no leading
    // `//!`/`#![` lines at all.
    let base = "use autumn_web::prelude::*;\n\nfn main() {}\n";
    let after_add = ensure_mods(base, &["models", "repositories", "routes", "schema"]);
    assert_ne!(after_add, base);
    let reverted =
        remove_main_mod_declarations(&after_add, &["models", "repositories", "routes", "schema"]);
    assert_eq!(reverted, base);
}

#[test]
fn remove_main_mod_declarations_leaves_other_shared_mods_when_only_some_missing() {
    let base = "fn main() {}\n";
    let after_add = ensure_mods(base, &["models", "jobs"]);
    let reverted = remove_main_mod_declarations(&after_add, &["jobs"]);
    assert!(reverted.contains("mod models;"));
    assert!(!reverted.contains("mod jobs;"));
}

#[test]
fn remove_main_mod_declarations_is_idempotent_when_absent() {
    let base = "fn main() {}\n";
    assert_eq!(remove_main_mod_declarations(base, &["models"]), base);
}
