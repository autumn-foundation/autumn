//! Plan file sets, reverts and name checks.

use super::*;

#[test]
fn plan_creates_expected_file_set() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "body:Text".into()],
        "20260427000000",
    )
    .unwrap();
    let p = paths(&plan);
    assert!(p.contains(&"src/models/post.rs".into()));
    assert!(p.contains(&"src/models/mod.rs".into()));
    assert!(p.contains(&"migrations/20260427000000_create_posts/up.sql".into()));
    assert!(p.contains(&"migrations/20260427000000_create_posts/down.sql".into()));
    assert!(p.contains(&"src/schema.rs".into()));
}

#[test]
fn plan_records_reverts_for_mod_decl_schema_table_and_cargo_deps() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(plan.reverts.iter().any(|r| matches!(
        r,
        crate::generate::emit::Revert::ModDecl { name, .. } if name == "post"
    )));
    assert!(plan.reverts.iter().any(|r| matches!(
        r,
        crate::generate::emit::Revert::SchemaTable { table, .. } if table == "posts"
    )));
    assert!(plan.reverts.iter().any(|r| matches!(
            r,
            crate::generate::emit::Revert::CargoDeps { names, .. } if names.iter().any(|n| n == "diesel")
        )));
}

#[test]
fn generate_then_destroy_model_round_trips_to_original_project_state() {
    // Like a real `autumn new` Cargo.toml: `diesel_migrations` is template-shipped, so
    // `Revert::CargoDeps` never removes it.
    let tmp = TempDir::new().unwrap();
    fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\ndiesel_migrations = \"2\"\n",
        )
        .unwrap();
    let cargo_path = tmp.path().join("Cargo.toml");
    let original_cargo = fs::read_to_string(&cargo_path).unwrap();

    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    assert!(tmp.path().join("src/models/post.rs").exists());

    // Destroy recomputes the plan; the migration dir is matched by suffix, so the
    // timestamp does not matter.
    let destroy_plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "99999999999999",
    )
    .unwrap();
    destroy_plan.revert(Flags::default()).unwrap();

    assert!(!tmp.path().join("src/models/post.rs").exists());
    assert!(!tmp.path().join("src/models/mod.rs").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
    assert!(
        fs::read_dir(tmp.path().join("migrations")).map_or(true, |mut d| d.next().is_none()),
        "migration directory must be removed"
    );
    assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
}

#[test]
fn destroying_one_of_two_models_keeps_shared_dep_the_other_still_needs() {
    let tmp = TempDir::new().unwrap();
    fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\ndiesel_migrations = \"2\"\n",
        )
        .unwrap();
    let cargo_path = tmp.path().join("Cargo.toml");

    plan_model(tmp.path(), "Post", &["owner:Uuid".into()], "20260427000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    plan_model(
        tmp.path(),
        "Comment",
        &["owner:Uuid".into()],
        "20260427000001",
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    assert!(fs::read_to_string(&cargo_path).unwrap().contains("uuid"));

    // Destroying Post alone must NOT strip `uuid` — Comment's model file
    // still uses it.
    plan_model(tmp.path(), "Post", &["owner:Uuid".into()], "99999999999999")
        .unwrap()
        .revert(Flags::default())
        .unwrap();

    assert!(!tmp.path().join("src/models/post.rs").exists());
    assert!(tmp.path().join("src/models/comment.rs").exists());
    let cargo_after = fs::read_to_string(&cargo_path).unwrap();
    assert!(
        cargo_after.contains("uuid"),
        "uuid must survive — Comment's model still uses it: {cargo_after}"
    );

    // Now destroy the last remaining model — `uuid` must finally go.
    plan_model(
        tmp.path(),
        "Comment",
        &["owner:Uuid".into()],
        "99999999999998",
    )
    .unwrap()
    .revert(Flags::default())
    .unwrap();
    assert!(!tmp.path().join("src/models/comment.rs").exists());
    assert!(
        !fs::read_to_string(&cargo_path).unwrap().contains("uuid"),
        "uuid must be removed once no model uses it anymore"
    );
}

#[test]
fn destroying_last_model_keeps_dep_still_used_by_hand_written_code() {
    // A dependency hand-written code also uses must survive destroying the last model that
    // needed it (#1048).
    let tmp = TempDir::new().unwrap();
    fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.6.0\"\ndiesel_migrations = \"2\"\n",
        )
        .unwrap();
    let cargo_path = tmp.path().join("Cargo.toml");

    plan_model(tmp.path(), "Post", &["owner:Uuid".into()], "20260427000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    // Hand-written code elsewhere in the project also uses `uuid`,
    // independent of the generated model.
    fs::create_dir_all(tmp.path().join("src/tasks")).unwrap();
    fs::write(
        tmp.path().join("src/tasks/cleanup.rs"),
        "pub fn new_id() -> uuid::Uuid {\n    uuid::Uuid::new_v4()\n}\n",
    )
    .unwrap();
    assert!(fs::read_to_string(&cargo_path).unwrap().contains("uuid"));

    plan_model(tmp.path(), "Post", &["owner:Uuid".into()], "99999999999999")
        .unwrap()
        .revert(Flags::default())
        .unwrap();

    assert!(!tmp.path().join("src/models/post.rs").exists());
    assert!(
        fs::read_to_string(&cargo_path).unwrap().contains("uuid"),
        "uuid must survive — hand-written src/tasks/cleanup.rs still uses it"
    );
}

#[test]
fn plan_rejects_lowercase_first_char() {
    let tmp = project();
    let err = plan_model(tmp.path(), "123Bad", &[], "20260427000000").unwrap_err();
    assert!(matches!(err, GenerateError::InvalidName(_, _)));
}

#[test]
fn plan_rejects_reserved_resource_names() {
    // Without this guard, `mod` → `src/models/mod.rs` would silently
    // overwrite the per-resource model file with the mod aggregator.
    for name in ["mod", "main", "lib", "Mod"] {
        let tmp = project();
        let err = plan_model(tmp.path(), name, &[], "20260427000000").unwrap_err();
        assert!(
            matches!(err, GenerateError::InvalidName(_, _)),
            "expected '{name}' to be rejected"
        );
    }
}

#[test]
fn plan_rejects_keyword_resource_names() {
    // `Type` → `mod type;` is invalid Rust syntax without raw idents.
    for name in ["Type", "type", "Match", "match", "Self", "Trait"] {
        let tmp = project();
        let err = plan_model(tmp.path(), name, &[], "20260427000000").unwrap_err();
        assert!(
            matches!(err, GenerateError::InvalidName(_, _)),
            "expected '{name}' to be rejected as a keyword"
        );
        assert!(
            err.to_string().contains("keyword"),
            "expected keyword error for '{name}'; got: {err}"
        );
    }
}

#[test]
fn plan_rejects_names_whose_table_model_cannot_infer() {
    // The plan names the table from the resource name; the bare
    // `#[autumn_web::model]` it emits reads the table back from the struct
    // name. These names lose a `_` on the way to `PascalCase`, so the two
    // disagree and the app names a missing schema module (#1753).
    for (name, table, inferred, suggestion) in [
        ("post_2", "post_2s", "post2s", "post2"),
        ("post_", "post_", "posts", "post"),
        ("blog__post", "blog__posts", "blog_posts", "blog_post"),
        ("HTTP_log", "http_logs", "h_t_t_p_logs", "h_t_t_p_log"),
    ] {
        let tmp = project();
        let err = plan_model(tmp.path(), name, &[], "20260427000000").unwrap_err();
        let msg = err.to_string();
        assert!(
            matches!(err, GenerateError::InvalidName(_, _)),
            "expected '{name}' to be rejected; got: {msg}"
        );
        for part in [table, inferred, suggestion] {
            assert!(
                msg.contains(&format!("'{part}'")),
                "'{part}' missing from: {msg}"
            );
        }
    }
}

#[test]
fn resource_name_check_alone_still_accepts_names_model_cannot_infer() {
    // `db pull` and the non-model generators share `validate_resource_name`.
    // Introspection writes `#[model(table = "post_2s")]` explicitly, so a
    // `post_2s` table must still pull; only the bare-`#[model]` generators
    // add `validate_table_inference`.
    for name in ["post_2", "post_", "blog__post", "HTTP_log"] {
        assert!(validate_resource_name(name).is_ok(), "{name}");
        assert!(validate_table_inference(name).is_err(), "{name}");
    }
}

#[test]
fn revert_plan_still_accepts_names_model_cannot_infer() {
    // `destroy model`/`destroy scaffold` must remove a `post_2` generated
    // before the check existed.
    let tmp = project();
    assert!(
        plan_model_with_options_for_revert(
            tmp.path(),
            "post_2",
            &[],
            "20260427000000",
            &ModelOptions::default(),
        )
        .is_ok()
    );
}

#[test]
fn plan_accepts_names_whose_table_model_infers() {
    for name in [
        "post2",
        "Post2",
        "blog_post",
        "BlogPost",
        "Blog_Post",
        "HTTPLog",
        "Person",
    ] {
        let tmp = project();
        assert!(
            plan_model(tmp.path(), name, &[], "20260427000000").is_ok(),
            "expected '{name}' to be accepted"
        );
    }
}

#[test]
fn plan_rejects_id_or_created_at_as_user_field() {
    // The model template always emits `id` and `created_at`.
    for token in ["id:i64", "created_at:NaiveDateTime"] {
        let tmp = project();
        let err = plan_model(tmp.path(), "Post", &[token.into()], "20260427000000").unwrap_err();
        assert!(
            matches!(err, GenerateError::InvalidField { .. }),
            "expected '{token}' to be rejected"
        );
        assert!(
            err.to_string().contains("reserved"),
            "expected reserved-field error for '{token}'; got: {err}"
        );
    }
}

#[test]
fn plan_rejects_unsupported_field_type() {
    // `money` is a kind since #3405, so the example is `Currency`.
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Post",
        &["price:Currency".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
}

#[test]
fn plan_outside_project_root_errors() {
    let tmp = TempDir::new().unwrap();
    let err = plan_model(tmp.path(), "Post", &[], "20260427000000").unwrap_err();
    assert!(matches!(err, GenerateError::NotInProject));
}
