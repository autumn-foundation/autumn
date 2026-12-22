//! Optimistic locking with `lock_version`.

use super::*;

// ── optimistic locking: `lock_version` (issue #1318) ────────────────────
//
// A field named `lock_version` opts the model into `#[lock_version]` (#575).

#[test]
fn lock_version_field_emits_lock_version_attribute() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("#[lock_version]\n    pub lock_version: i32,"),
        "a `lock_version` column must carry the framework's `#[lock_version]` \
             attribute so `#[repository]` update raises RepositoryError::Conflict: {model}"
    );
}

#[test]
fn lock_version_column_gets_sql_default_zero() {
    // `#[lock_version]` excludes the column from `NewPost`, so the INSERT
    // omits it — without a SQL DEFAULT every create would fail on the
    // NOT NULL constraint.
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("lock_version INTEGER NOT NULL DEFAULT 0"),
        "got:\n{up}"
    );
}

#[test]
fn position_field_emits_position_attribute() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Task",
        &["title:String".into(), "rank:position".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/task.rs")).unwrap();
    assert!(
        model.contains("#[position]\n    pub rank: i64,"),
        "a `position` column must carry the framework's `#[position]` attribute so it is \
             excluded from New/UpdateTask: {model}"
    );
}

#[test]
fn position_column_gets_sql_default_zero() {
    // `#[position]` excludes the column from `NewTask`, so the INSERT
    // omits it — without a SQL DEFAULT every create would fail on the
    // NOT NULL constraint before the repository's insert hook overwrites
    // the placeholder with the real next-in-scope value.
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Task",
        &["title:String".into(), "rank:position".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_tasks/up.sql"),
    )
    .unwrap();
    assert!(up.contains("rank BIGINT NOT NULL DEFAULT 0"), "got:\n{up}");
}

#[test]
fn lock_version_bigint_is_also_supported() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i64".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("#[lock_version]\n    pub lock_version: i64,"),
        "got:\n{model}"
    );
}

#[test]
fn model_without_lock_version_emits_no_lock_version_attribute() {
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
    assert!(!model.contains("lock_version"), "got:\n{model}");
}

#[test]
fn lock_version_with_non_integer_type_is_rejected() {
    // Silently ignoring the field would leave the author believing they
    // opted into optimistic locking when they did not.
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:String".into()],
        "20260427000000",
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("lock_version") && msg.contains("i32"),
        "the error must name the field and the supported types: {msg}"
    );
}

#[test]
fn a_model_with_no_insertable_columns_is_rejected() {
    // Every column DB-managed gives an empty `NewPost`, whose `Insertable` derive does not
    // compile. The scaffold delegates here, so the guard lives on this path.
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Post",
        &["lock_version:i32".into()],
        "20260427000000",
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("no insertable columns") && msg.contains("NewPost"),
        "got: {msg}"
    );

    // The mixed case: two columns declared, none left after `--default`
    // drops one and `#[lock_version]` drops the other.
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
        &ModelOptions {
            defaults: vec!["title=x".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        format!("{err}").contains("no insertable columns"),
        "got: {err}"
    );

    // One ordinary column alongside is enough.
    let tmp = project();
    plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
    )
    .expect("a lock column plus an ordinary column must generate");
}

#[test]
fn destroying_a_legacy_lock_version_model_is_never_blocked_by_the_new_checks() {
    // `destroy model` recomputes the plan it reverts, so a generation-only refusal would fire
    // before `Plan::revert` sees `--force` and strand the files.
    for cols in [
        vec!["title:String".to_owned(), "lock_version:String".to_owned()],
        vec![
            "title:String".to_owned(),
            "lock_version:Option<i32>".to_owned(),
        ],
        vec!["lock_version:i32".to_owned()],
    ] {
        let tmp = project();
        let plan = plan_model_with_options_for_revert(
            tmp.path(),
            "Post",
            &cols,
            "20260427000000",
            &ModelOptions::default(),
        );
        assert!(
            plan.is_ok(),
            "destroying a legacy model with {cols:?} must plan: {:?}",
            plan.err()
        );
    }

    // Structural errors still apply on the revert path — without a valid
    // field list there is no plan to revert at all.
    let tmp = project();
    assert!(
        plan_model_with_options_for_revert(
            tmp.path(),
            "Post",
            &["title:NotAType".to_owned()],
            "20260427000000",
            &ModelOptions::default(),
        )
        .is_err(),
        "a malformed field list must still fail on the revert path"
    );
}

#[test]
fn a_lock_version_seeded_at_its_ceiling_is_rejected() {
    // The generated UPDATE increments the column in SQL, and Postgres raises `integer out of
    // range` instead of wrapping, so a seed at the maximum fails the first save on every row.
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
        &ModelOptions {
            defaults: vec!["lock_version=2147483647".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("2147483647") && msg.contains("i64"),
        "the refusal must name the ceiling and the way out: {msg}"
    );

    // `i64` has its own, much higher ceiling.
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i64".into()],
        "20260427000000",
        &ModelOptions {
            defaults: vec!["lock_version=9223372036854775807".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        format!("{err}").contains("9223372036854775807"),
        "got: {err}"
    );

    // An i32 ceiling is fine on an i64 column, and any seed below the
    // ceiling is fine on either — the counter can still be incremented.
    for (ty, seed) in [
        ("lock_version:i64", "lock_version=2147483647"),
        ("lock_version:i32", "lock_version=2147483646"),
        ("lock_version:i32", "lock_version=5"),
    ] {
        let tmp = project();
        plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into(), ty.into()],
            "20260427000000",
            &ModelOptions {
                defaults: vec![seed.into()],
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{ty} seeded {seed} must be accepted: {e}"));
    }
}

#[test]
fn unique_lock_version_is_rejected() {
    // The column is DB-managed and defaults to 0 on every insert, so a
    // unique index on it would reject the second row ever created — and
    // the `--default` + `unique` guard above never sees the pairing,
    // because the lock column's default is injected after it runs.
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
        &ModelOptions {
            uniques: vec!["lock_version".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("lock_version") && msg.contains("unique"),
        "got: {msg}"
    );
}

#[test]
fn lock_version_emits_a_plan_warning_so_the_opt_in_is_never_silent() {
    // `lock_version` is a magic name: declaring it changes what the column
    // *is*. Someone who wanted an ordinary counter must be told.
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:i32".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("optimistic locking") && w.contains("Rename")),
        "expected an opt-in warning naming the escape hatch: {:?}",
        plan.warnings
    );

    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        !plan.warnings.iter().any(|w| w.contains("lock")),
        "a model without the column must not warn: {:?}",
        plan.warnings
    );
}

#[test]
fn nullable_lock_version_is_rejected() {
    // `Option<i32>`, not `i32?` — the latter is not this DSL's nullable
    // spelling, so it fails in the type parser and never reaches the
    // optimistic-locking guard this test is about.
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "lock_version:Option<i32>".into()],
        "20260427000000",
    )
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("lock_version") && msg.contains("non-nullable"),
        "the nullability guard must be what rejects it: {msg}"
    );
}

/// Review finding (AC6 hole): `--index` is the third spelling of "make this
/// column equality-queryable". A B-tree index over randomized ciphertext
/// can never serve a lookup, so it is pure write amplification that also
/// advertises a queryability the column does not have.
#[test]
fn index_flag_on_randomized_encrypted_field_is_rejected() {
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Account",
        &["api_token:String{encrypted}".into()],
        "20260427000000",
        &ModelOptions {
            indexes: vec!["api_token".into()],
            ..ModelOptions::default()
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

/// …but on a DETERMINISTIC column an index is exactly what makes the mode
/// worth its equality-leakage cost, so it is allowed.
#[test]
fn index_flag_on_deterministic_encrypted_field_is_allowed() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Account",
        &["email:String{encrypted:deterministic}".into()],
        "20260427000000",
        &ModelOptions {
            indexes: vec!["email".into()],
            ..ModelOptions::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_accounts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("CREATE INDEX idx_accounts_email ON accounts (email);"),
        "up.sql: {up}"
    );
}

/// Review finding: the shard is chosen by hashing the column value, which
/// is ciphertext on disk — unusable for a randomized column, and a
/// plaintext-equality leak at the topology level for a deterministic one.
#[test]
fn shard_key_on_an_encrypted_field_is_rejected() {
    for mode in ["encrypted", "encrypted:deterministic"] {
        let tmp = project();
        let err = plan_model_with_options(
            tmp.path(),
            "Account",
            &[format!("tenant:String{{{mode}}}")],
            "20260427000000",
            &ModelOptions {
                sharded: true,
                shard_key: Some("tenant".into()),
                ..ModelOptions::default()
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("tenant"), "must name the field: {msg}");
        assert!(msg.contains("shard-key"), "must name the flag: {msg}");
    }
}

/// The generation-only encryption refusals must NOT fire while `destroy`
/// recomputes the plan it is about to revert — that would strand exactly
/// the files the user asked to delete, before `Plan::revert` ever sees
/// `--force`. (Same posture as `validate_lock_version_field`.)
#[test]
fn destroy_recompute_skips_the_generation_only_encryption_refusals() {
    let tmp = project();
    let options = ModelOptions {
        uniques: vec!["api_token".into()],
        ..ModelOptions::default()
    };
    // Generating this is refused…
    assert!(
        plan_model_with_options(
            tmp.path(),
            "Account",
            &["api_token:String{encrypted}".into()],
            "20260427000000",
            &options,
        )
        .is_err()
    );
    // …but recomputing it for a destroy must still produce a plan.
    assert!(
        plan_model_with_options_for_revert(
            tmp.path(),
            "Account",
            &["api_token:String{encrypted}".into()],
            "20260427000000",
            &options,
        )
        .is_ok(),
        "destroy must be able to recompute a plan it is about to revert"
    );
}

/// The shared `comments` migration, as `comments:commentable` writes it.
fn project_with_the_shared_comments_table() -> TempDir {
    let tmp = project();
    let dir = tmp
        .path()
        .join("migrations/202604270000002_create_comments");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("up.sql"),
        crate::generate::commentable::up_sql(autumn_web::config::DatabaseBackend::Postgres),
    )
    .unwrap();
    tmp
}

/// #2283, the other order: a `Comment` model after the shared table writes
/// a second `CREATE TABLE comments`, and `migrate` stops.
#[test]
fn a_comment_model_over_the_shared_table_is_refused() {
    let tmp = project_with_the_shared_comments_table();
    let err = plan_model(
        tmp.path(),
        "Comment",
        &["body:Text".into()],
        "20260427000000",
    )
    .expect_err("the shared table already uses the name `comments`");
    let message = err.to_string();
    assert!(message.contains("`comments`"), "{message}");
    assert!(message.contains("shared"), "{message}");
}

/// The same collision in one command: the model's own table and the shared
/// table are both `comments`.
#[test]
fn a_commentable_comment_model_is_refused() {
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Comment",
        &["body:Text".into(), "comments:commentable".into()],
        "20260427000000",
    )
    .expect_err("two `CREATE TABLE comments` in one plan");
    assert!(err.to_string().contains("shared"), "{err}");
}

/// `destroy` must still remove a `Comment` model.
#[test]
fn a_comment_model_revert_is_not_refused() {
    let tmp = project_with_the_shared_comments_table();
    assert!(
        plan_model_with_options_for_revert(
            tmp.path(),
            "Comment",
            &["body:Text".into()],
            "20260427000000",
            &ModelOptions::default(),
        )
        .is_ok()
    );
}

/// The old behaviour left two migrations: the plain `Comment` one and the
/// shared one. The shared one stands alone, so `destroy` of `Comment` is
/// the repair and must not be refused.
#[test]
fn a_comment_model_revert_is_allowed_when_the_shared_migration_stands_alone() {
    let tmp = project_with_the_shared_comments_table();
    let plain = tmp.path().join("migrations/20260101000000_create_comments");
    fs::create_dir_all(&plain).unwrap();
    fs::write(
        plain.join("up.sql"),
        "CREATE TABLE comments (id BIGSERIAL PRIMARY KEY, body TEXT NOT NULL);\n",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("src/models")).unwrap();
    fs::write(
        tmp.path().join("src/models/post.rs"),
        "#[commentable]\npub struct Post {}\n",
    )
    .unwrap();

    assert!(
        plan_model_with_options_for_revert(
            tmp.path(),
            "Comment",
            &["body:Text".into()],
            "20260101000000",
            &ModelOptions::default(),
        )
        .is_ok()
    );
}
