//! Enum field defaults and nullable enum fields.

use super::*;

// ── enum field: --default (issue #1030) ─────────────────────────────────

#[test]
fn enum_sql_default_literal_quotes_variant() {
    let fields = parse_fields(&["status:enum{draft,published,archived}".into()]).unwrap();
    let metadata = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["status=draft".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        metadata.defaults().get("status").map(String::as_str),
        Some("'draft'")
    );
}

#[test]
fn enum_sql_default_literal_accepts_quoted_variant() {
    // `--default status="draft"`/`status='draft'` must unquote the same
    // way the String/Text arm does (shared `unquote_default_value`).
    let fields = parse_fields(&["status:enum{draft,published}".into()]).unwrap();
    for token in ["status=\"draft\"", "status='draft'"] {
        let metadata = parse_model_metadata(
            &fields,
            &ModelOptions {
                defaults: vec![token.into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            metadata.defaults().get("status").map(String::as_str),
            Some("'draft'"),
            "token '{token}' should unquote to 'draft'"
        );
    }
}

#[test]
fn enum_default_unknown_variant_errors_at_generate_time() {
    let fields = parse_fields(&["status:enum{draft,published,archived}".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["status=bogus".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("bogus"), "got: {msg}");
    assert!(msg.contains("draft"), "got: {msg}");
    assert!(msg.contains("published"), "got: {msg}");
    assert!(msg.contains("archived"), "got: {msg}");
}

#[test]
fn unique_field_with_default_is_rejected() {
    // A defaulted field is left out of the scaffold form, so a `unique` + `--default` column
    // would have no input to show a duplicate-value error against (#1032).
    let fields = parse_fields(&["email:String:unique".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["email='a@b.com'".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("email"), "got: {msg}");
    assert!(msg.contains("unique"), "got: {msg}");
    assert!(msg.contains("default"), "got: {msg}");
}

#[test]
fn unique_flag_field_with_default_is_rejected() {
    // Same, via the `--unique` flag: `apply_unique_flags` runs before
    // `parse_model_metadata` sees the `--default`.
    let mut fields = parse_fields(&["email:String".into()]).unwrap();
    apply_unique_flags(&mut fields, &["email".to_owned()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["email='a@b.com'".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
}

#[test]
fn enum_default_emits_rust_default_impl_and_sql_default() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Post",
        &["status:enum{draft,published,archived}".into()],
        "20260427000000",
        &ModelOptions {
            defaults: vec!["status=draft".into()],
            ..Default::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("#[derive(")
            && model.contains("Default")
            && model.contains("pub enum Status"),
        "expected Default in the enum's derive list: {model}"
    );
    assert!(
        model.contains("#[default]\n    #[serde(rename = \"draft\")]\n    Draft,"),
        "expected #[default] on the Draft variant: {model}"
    );
    assert!(
        model.contains("#[default]\n    pub status: Status,"),
        "field-level #[default] marker must still be emitted so status is \
             excluded from NewPost: {model}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(up.contains("DEFAULT 'draft'"), "got:\n{up}");
}

// ── enum field: nullable (issue #1030) ──────────────────────────────────

#[test]
fn nullable_enum_model_field_is_option() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["status:Option<enum{draft,published}>".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("pub status: Option<Status>,"),
        "got:\n{model}"
    );

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(up.contains("status TEXT NULL"), "got:\n{up}");
    assert!(
        up.contains("CHECK (status IN ('draft', 'published'))"),
        "got:\n{up}"
    );
}

#[test]
fn execute_writes_idiomatic_model() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into(), "published:bool".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(model.contains("#[autumn_web::model]"));
    assert!(model.contains("pub struct Post"));
    assert!(model.contains("pub title: String,"));
    assert!(model.contains("pub published: bool,"));
    assert!(model.contains("#[id]"));
    assert!(model.contains("pub id: i64,"));
    assert!(model.contains("created_at: autumn_web::time::civil::DateTime"));

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(up.contains("CREATE TABLE posts ("));
    assert!(up.contains("title TEXT NOT NULL"));
    assert!(up.contains("published BOOLEAN NOT NULL"));
    assert!(up.contains("id BIGSERIAL PRIMARY KEY"));

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(schema.contains("posts (id)"));
    assert!(schema.contains("title -> Text,"));
}

#[test]
fn rerunning_with_force_overwrites_model_but_appends_schema() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    // Second run: same model, --force.
    let plan2 = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427100000",
    )
    .unwrap();
    plan2
        .execute(Flags {
            force: true,
            dry_run: false,
        })
        .unwrap();

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    // Only one `posts (id)` block — append is idempotent.
    assert_eq!(schema.matches("posts (id)").count(), 1);
}

#[test]
fn dry_run_writes_nothing() {
    let tmp = project();
    let plan = plan_model(tmp.path(), "Post", &[], "20260427000000").unwrap();
    plan.execute(Flags {
        dry_run: true,
        force: false,
    })
    .unwrap();
    assert!(!tmp.path().join("src/models/post.rs").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
}

#[test]
fn collision_reports_clean_path() {
    let tmp = project();
    // Pre-create the file so the next run collides.
    let dir = tmp.path().join("src/models");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("post.rs"), "// existing").unwrap();
    let plan = plan_model(tmp.path(), "Post", &[], "20260427000000").unwrap();
    let err = plan.execute(Flags::default()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("post.rs"));
}

#[test]
fn modify_actions_marked_correctly() {
    let tmp = project();
    let plan = plan_model(tmp.path(), "Post", &[], "20260427000000").unwrap();
    let modify_count = plan
        .actions
        .iter()
        .filter(|a| matches!(a, Action::Modify { .. }))
        .count();
    // mod.rs, schema.rs, and Cargo.toml are always Modify.
    assert!(modify_count >= 3);
}

#[test]
fn ensure_cargo_dependencies_appends_missing() {
    let original = "[package]\n\
name = \"x\"\n\
\n\
[dependencies]\n\
autumn-web = \"0.3\"\n";
    let updated = ensure_cargo_dependencies(
        original,
        &[
            ("chrono", "\"0.4\""),
            ("autumn-web", "\"99\""), // already present — must not duplicate
        ],
    );
    assert!(updated.contains("autumn-web = \"0.3\""));
    assert!(updated.contains("chrono = \"0.4\""));
    assert_eq!(updated.matches("autumn-web =").count(), 1);
}

#[test]
fn remove_cargo_dependencies_restores_original() {
    let original = "[package]\n\
name = \"x\"\n\
\n\
[dependencies]\n\
autumn-web = \"0.3\"\n";
    let updated = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\"")]);
    assert_ne!(updated, original);
    let reverted = remove_cargo_dependencies(&updated, &["chrono"]);
    assert_eq!(reverted, original);
}

#[test]
fn remove_cargo_dependencies_removes_only_named_crates() {
    let original = "[dependencies]\nautumn-web = \"0.3\"\n";
    let updated = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\""), ("serde", "\"1\"")]);
    let reverted = remove_cargo_dependencies(&updated, &["chrono"]);
    assert!(!reverted.contains("chrono"));
    assert!(reverted.contains("serde = \"1\""));
    assert!(reverted.contains("autumn-web = \"0.3\""));
}

#[test]
fn remove_cargo_dependencies_is_idempotent_when_absent() {
    let original = "[dependencies]\nautumn-web = \"0.3\"\n";
    assert_eq!(remove_cargo_dependencies(original, &["chrono"]), original);
}

#[test]
fn remove_cargo_dependencies_does_not_touch_prefix_sharing_crate() {
    let original = "[dependencies]\ndiesel-async = \"0.8\"\n";
    assert_eq!(remove_cargo_dependencies(original, &["diesel"]), original);
}

#[test]
fn remove_cargo_dependencies_collapses_now_empty_section_created_from_scratch() {
    // Mirrors `ensure_cargo_dependencies`'s "no [dependencies] section
    // yet" branch: a minimal project with none at all.
    let original = "[package]\nname = \"x\"\n";
    let updated = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\"")]);
    assert_ne!(updated, original);
    let reverted = remove_cargo_dependencies(&updated, &["chrono"]);
    assert_eq!(reverted, original);
}

#[test]
fn ensure_cargo_dependencies_idempotent() {
    let original = "[package]\nname = \"x\"\n\n[dependencies]\nchrono = \"0.4\"\n";
    let once = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\"")]);
    let twice = ensure_cargo_dependencies(&once, &[("chrono", "\"0.4\"")]);
    assert_eq!(once, twice);
    assert_eq!(once, original);
}

#[test]
fn ensure_cargo_dependencies_inserts_before_next_section() {
    let original = "[package]\nname = \"x\"\n\n\
[dependencies]\nautumn-web = \"0.3\"\n\n\
[dev-dependencies]\ntempfile = \"3\"\n";
    let updated = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\"")]);
    let chrono_pos = updated.find("chrono = \"0.4\"").unwrap();
    let dev_deps_pos = updated.find("[dev-dependencies]").unwrap();
    assert!(
        chrono_pos < dev_deps_pos,
        "chrono must land in [dependencies], not [dev-dependencies]"
    );
}

#[test]
fn ensure_cargo_dependencies_treats_array_of_tables_as_boundary() {
    // `[[bin]]` is an array-of-tables header — it must terminate the
    // `[dependencies]` block. Without this, generated deps land *inside*
    // the `[[bin]]` entry and Cargo silently ignores them.
    let original = "[package]\nname = \"x\"\n\n\
[dependencies]\nautumn-web = \"0.3\"\n\n\
[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\n";
    let updated = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\"")]);
    let chrono_pos = updated.find("chrono = \"0.4\"").unwrap();
    let bin_pos = updated.find("[[bin]]").unwrap();
    assert!(
        chrono_pos < bin_pos,
        "chrono must land in [dependencies], not inside [[bin]]:\n{updated}"
    );
}

#[test]
fn ensure_cargo_dependencies_recognises_subtable_form() {
    // `[dependencies.chrono]` is the table-form way to declare a dep.
    // The scanner must treat that header as part of `[dependencies]`,
    // not as the next section, AND must recognise that `chrono` is
    // already declared so we don't duplicate it.
    let original = "[package]\nname = \"x\"\n\n\
[dependencies]\nautumn-web = \"0.3\"\n\n\
[dependencies.chrono]\nversion = \"0.4\"\nfeatures = [\"serde\"]\n";
    let updated = ensure_cargo_dependencies(
        original,
        &[
            ("chrono", "\"99\""), // already declared via subtable — must not duplicate
            ("diesel", "\"2\""),
        ],
    );
    // `chrono` already declared via [dependencies.chrono] — must not be
    // re-added in shorthand form.
    assert!(
        !updated.contains("chrono = \"99\""),
        "[dependencies.chrono] subtable form must count as 'chrono is declared':\n{updated}"
    );
    // `diesel` was missing and should land inside [dependencies] — i.e.
    // before the [dependencies.chrono] subtable header.
    let diesel_pos = updated.find("diesel = \"2\"").unwrap();
    let chrono_subtable_pos = updated.find("[dependencies.chrono]").unwrap();
    assert!(
        diesel_pos < chrono_subtable_pos,
        "new dep must land inside [dependencies], above any [dependencies.X] subtable:\n{updated}"
    );
}

#[test]
fn dep_subtable_crate_name_parses_canonical_form() {
    assert_eq!(
        dep_subtable_crate_name("[dependencies.chrono]"),
        Some("chrono")
    );
    assert_eq!(
        dep_subtable_crate_name("  [dependencies.chrono] # opt"),
        Some("chrono")
    );
    // Non-dependency tables, dev-deps, and bare `[dependencies]` are not
    // subtable forms.
    assert_eq!(dep_subtable_crate_name("[dependencies]"), None);
    assert_eq!(dep_subtable_crate_name("[dev-dependencies.chrono]"), None);
    assert_eq!(dep_subtable_crate_name("[package]"), None);
    assert_eq!(dep_subtable_crate_name("[[bin]]"), None);
}

#[test]
fn ensure_cargo_dependencies_skips_commented_out_entries() {
    let original = "[dependencies]\n# autumn-web = \"0.2\"\n";
    let updated = ensure_cargo_dependencies(original, &[("autumn-web", "\"0.3\"")]);
    assert!(updated.contains("autumn-web = \"0.3\""));
}

#[test]
fn ensure_cargo_dependencies_handles_header_with_trailing_comment() {
    // `[dependencies] # shared deps` is valid TOML — must not be treated
    // as a missing section.
    let original = "[dependencies] # shared deps\nautumn-web = \"0.3\"\n";
    let updated = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\"")]);
    // No second `[dependencies]` table appended.
    assert_eq!(
        updated.matches("[dependencies]").count(),
        1,
        "duplicate [dependencies] table appended:\n{updated}"
    );
    assert!(updated.contains("chrono = \"0.4\""));
}

#[test]
fn ensure_cargo_dependencies_treats_indented_section_as_a_header() {
    // Indented headers are accepted by cargo and our scanner mustn't
    // treat them as bare dep entries.
    let original = "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"0.3\"\n\n  [dev-dependencies]\ntempfile = \"3\"\n";
    let updated = ensure_cargo_dependencies(original, &[("chrono", "\"0.4\"")]);
    let chrono_pos = updated.find("chrono = \"0.4\"").unwrap();
    let dev_deps_pos = updated.find("[dev-dependencies]").unwrap();
    assert!(
        chrono_pos < dev_deps_pos,
        "chrono must land in [dependencies], not [dev-dependencies]"
    );
}

#[test]
fn existing_dep_version_below_detects_old_base64() {
    // Shorthand and inline-table forms below 0.22 → true.
    assert!(existing_dep_version_below(
        "[dependencies]\nbase64 = \"0.13\"\n",
        "base64",
        0,
        22
    ));
    assert!(existing_dep_version_below(
        "[dependencies]\nbase64 = { version = \"0.20\" }\n",
        "base64",
        0,
        22
    ));
    // Leading caret/comparator is tolerated.
    assert!(existing_dep_version_below(
        "[dependencies]\nbase64 = \"^0.21\"\n",
        "base64",
        0,
        22
    ));
    // At or above the floor → no warning.
    assert!(!existing_dep_version_below(
        "[dependencies]\nbase64 = \"0.22\"\n",
        "base64",
        0,
        22
    ));
    assert!(!existing_dep_version_below(
        "[dependencies]\nbase64 = \"0.22.1\"\n",
        "base64",
        0,
        22
    ));
    assert!(!existing_dep_version_below(
        "[dependencies]\nbase64 = \"1.0\"\n",
        "base64",
        0,
        22
    ));
    // Absent crate → no warning.
    assert!(!existing_dep_version_below(
        "[dependencies]\nserde = \"1\"\n",
        "base64",
        0,
        22
    ));
    // `[dependencies.base64]` subtable with an old `version` key → warn.
    assert!(existing_dep_version_below(
        "[dependencies]\n[dependencies.base64]\nversion = \"0.13\"\n",
        "base64",
        0,
        22
    ));
    // Subtable under a populated `[dependencies]` table, old version → warn.
    assert!(existing_dep_version_below(
        "[dependencies]\nserde = \"1\"\n\n[dependencies.base64]\nversion = \"0.13\"\nfeatures = [\"std\"]\n",
        "base64",
        0,
        22
    ));
    // `[dependencies.base64]` subtable at/above the floor → no warning.
    assert!(!existing_dep_version_below(
        "[dependencies]\n[dependencies.base64]\nversion = \"0.22\"\n",
        "base64",
        0,
        22
    ));
    // Subtable with NO `version` key → undeterminable → warn conservatively.
    assert!(existing_dep_version_below(
        "[dependencies]\n[dependencies.base64]\nworkspace = true\n",
        "base64",
        0,
        22
    ));
    // Shorthand workspace inheritance is undeterminable → warn (the crate is
    // declared, but we can't prove it's new enough).
    assert!(existing_dep_version_below(
        "[dependencies]\nbase64 = { workspace = true }\n",
        "base64",
        0,
        22
    ));
    // A commented-out old pin must not trip the check (crate is absent).
    assert!(!existing_dep_version_below(
        "[dependencies]\n# base64 = \"0.13\"\n",
        "base64",
        0,
        22
    ));
}

#[test]
fn warn_if_existing_dep_below_version_records_one_warning() {
    let mut plan = Plan::new(std::path::PathBuf::from("."));
    warn_if_existing_dep_below_version(
        &mut plan,
        "[dependencies]\nbase64 = \"0.13\"\n",
        "base64",
        0,
        22,
    );
    assert_eq!(plan.warnings.len(), 1, "warnings: {:?}", plan.warnings);
    assert!(plan.warnings[0].contains("base64"));

    let mut plan = Plan::new(std::path::PathBuf::from("."));
    warn_if_existing_dep_below_version(
        &mut plan,
        "[dependencies]\nbase64 = \"0.22\"\n",
        "base64",
        0,
        22,
    );
    assert!(plan.warnings.is_empty(), "warnings: {:?}", plan.warnings);

    // Subtable pin below the floor fires exactly one warning.
    let mut plan = Plan::new(std::path::PathBuf::from("."));
    warn_if_existing_dep_below_version(
        &mut plan,
        "[dependencies]\n[dependencies.base64]\nversion = \"0.13\"\n",
        "base64",
        0,
        22,
    );
    assert_eq!(plan.warnings.len(), 1, "warnings: {:?}", plan.warnings);
    assert!(plan.warnings[0].contains("base64"));
}

#[test]
fn plan_includes_cargo_toml_modification() {
    let tmp = project();
    let plan = plan_model(tmp.path(), "Post", &[], "20260427000000").unwrap();
    assert!(
        plan.actions
            .iter()
            .any(|a| a.path().ends_with("Cargo.toml")),
        "plan must touch Cargo.toml so generated code compiles"
    );
}

#[test]
fn execute_adds_diesel_but_not_chrono_to_cargo_toml() {
    let tmp = TempDir::new().unwrap();
    // Realistic `autumn new` Cargo.toml.
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\nedition = \"2024\"\n\n\
[dependencies]\nautumn-web = \"0.3\"\n",
    )
    .unwrap();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let cargo_toml = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    for dep in [
        "diesel",
        "diesel-async",
        "serde",
        "serde_json",
        "diesel_migrations",
    ] {
        assert!(
            cargo_toml.contains(&format!("{dep} =")),
            "missing '{dep}' in Cargo.toml after `generate model`:\n{cargo_toml}"
        );
    }
    // Date and time fields name `autumn_web::time`; neither chrono nor diesel's chrono
    // feature may come back.
    assert!(!cargo_toml.contains("chrono"), "{cargo_toml}");
}

#[test]
fn execute_adds_uuid_dependencies_for_uuid_fields() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\nedition = \"2024\"\n\n\
[dependencies]\nautumn-web = \"0.3\"\n",
    )
    .unwrap();

    let plan = plan_model(
        tmp.path(),
        "ApiToken",
        &["token:Uuid".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let cargo_toml = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo_toml.contains("uuid = { version = \"1\", features = [\"serde\"] }"),
        "uuid::Uuid fields need a direct uuid dependency with serde support:\n{cargo_toml}"
    );
    assert!(
        cargo_toml.contains("diesel = { version = \"2\", features = [\"postgres\", \"uuid\"] }"),
        "Diesel schema Uuid fields need diesel's uuid feature:\n{cargo_toml}"
    );
}
