//! `{translatable}` per-locale content.

use super::*;

// ── `{translatable}` per-locale content (issue #1384) ───────────────────

/// AC7 (negative half): a model with no `{translatable}` field renders
/// exactly as before — the attribute never leaks into the ordinary path.
#[test]
fn model_file_without_translatable_field_emits_no_attribute() {
    let fields =
        crate::generate::dsl::parse_fields(&["title:String".into(), "body:Text".into()]).unwrap();
    let model = render_model_file_for_test("Post", "posts", &fields);
    assert!(
        !model.contains("#[translatable"),
        "nothing declared translatable, so no attribute should render; got:\n{model}"
    );
    assert!(!model.contains("Translated"), "got:\n{model}");
}

/// AC1: the DSL token re-emits as `#[translatable]` on a field typed as the
/// per-locale container, and a plain column in the same model is untouched.
#[test]
fn model_file_emits_translatable_attribute_and_container_type() {
    let fields = crate::generate::dsl::parse_fields(&[
        "title:String{translatable}".into(),
        "body:Text{translatable}".into(),
        "slug:String".into(),
    ])
    .unwrap();
    let model = render_model_file_for_test("Post", "posts", &fields);
    assert!(
        model.contains("    #[translatable]\n    pub title: autumn_web::i18n::Translated,"),
        "got:\n{model}"
    );
    assert!(
        model.contains("    #[translatable]\n    pub body: autumn_web::i18n::Translated,"),
        "got:\n{model}"
    );
    assert!(model.contains("    pub slug: String,"), "got:\n{model}");
    assert!(
        !model.contains("#[translatable]\n    pub slug"),
        "plain column must not pick up the attribute; got:\n{model}"
    );
}

/// AC1 + AC6 end to end through the real planner: the emitted model,
/// `schema.rs` entry, migration DDL and `Cargo.toml` feature all land
/// together, so a `generate model` with a translatable column produces a
/// project that actually builds.
#[test]
fn translatable_model_plan_emits_model_schema_migration_and_feature() {
    let tmp = project_with_autumn_web_dep();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String{translatable}".into(), "slug:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("    #[translatable]\n    pub title: autumn_web::i18n::Translated,"),
        "model: {model}"
    );

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(schema.contains("title -> Text,"), "schema: {schema}");

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("title TEXT NOT NULL DEFAULT '{}'"),
        "up.sql: {up}"
    );
    // What the generator wrote classifies as safe.
    assert!(
        crate::migrate::safety::is_safe(&crate::migrate::safety::classify_sql(&up)),
        "generated migration must classify safe: {up}"
    );

    // The container type lives behind the non-default `i18n` feature.
    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("i18n"),
        "generate model must enable autumn-web's `i18n` feature: {cargo}"
    );
}

/// #1384 (Codex round 5): `autumn destroy model` must be able to take the
/// non-default `i18n` feature back out. The revert has to be registered
/// unconditionally — on the destroy path the feature is already present, so
/// the Cargo.toml edit is a no-op and a revert pushed only when the edit
/// changed something would never exist where it is needed.
#[test]
fn a_translatable_model_registers_a_revert_for_the_i18n_feature() {
    let tmp = project_with_autumn_web_dep();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String{translatable}".into()],
        "20260427000000",
    )
    .unwrap();
    let has_feature_revert = plan.reverts.iter().any(|r| {
        matches!(
            r,
            crate::generate::emit::Revert::CargoAutumnWebFeature { feature, owner_dir, .. }
                if feature == "i18n"
                    && owner_dir.as_deref() == Some(&tmp.path().join("src/models"))
        )
    });
    assert!(
        has_feature_revert,
        "expected a CargoAutumnWebFeature revert owned by src/models, got {:?}",
        plan.reverts
    );

    // Recomputing the plan against a project that ALREADY has the feature
    // (the destroy path) still registers it.
    plan.execute(Flags::default()).unwrap();
    let replanned = plan_model(
        tmp.path(),
        "Post",
        &["title:String{translatable}".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        replanned.reverts.iter().any(|r| matches!(
            r,
            crate::generate::emit::Revert::CargoAutumnWebFeature { feature, .. }
                if feature == "i18n"
        )),
        "the revert must survive a replan where the feature is already present"
    );
}

/// A model with no translatable column must not gain the `i18n` feature.
#[test]
fn a_plain_model_plan_does_not_enable_the_i18n_feature() {
    let tmp = project_with_autumn_web_dep();
    let before = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap_or_default();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let after = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap_or_default();
    assert_eq!(before.contains("i18n"), after.contains("i18n"));
}

/// The flag spellings bypass `parse_field`'s cross-checks (they are folded
/// in afterwards), so they need their own refusal — otherwise `--unique`
/// ships a UNIQUE index over a JSON container and `--index`/`--searchable`
/// emit a model the `#[model]` macro rejects.
#[test]
fn translatable_columns_refuse_the_flag_spellings_of_their_restrictions() {
    let cases: [(&str, ModelOptions); 4] = [
        (
            "--unique",
            ModelOptions {
                uniques: vec!["title".into()],
                ..ModelOptions::default()
            },
        ),
        (
            "--index",
            ModelOptions {
                indexes: vec!["title".into()],
                ..ModelOptions::default()
            },
        ),
        (
            "--searchable",
            ModelOptions {
                searchable: vec!["title".into()],
                ..ModelOptions::default()
            },
        ),
        (
            "--shard-key",
            ModelOptions {
                shard_key: Some("title".into()),
                ..ModelOptions::default()
            },
        ),
    ];
    for (flag, options) in cases {
        let tmp = project();
        let err = plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String{translatable}".into()],
            "20260427000000",
            &options,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("translatable"), "{flag}: {err}");
        assert!(err.contains("title"), "{flag}: {err}");
    }
}
