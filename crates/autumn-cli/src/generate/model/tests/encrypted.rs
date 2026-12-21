//! `{encrypted}` at-rest column encryption.

use super::*;

// ── `{encrypted}` at-rest column encryption (issue #1340) ───────────────

/// AC3 (negative half): a model with no `{encrypted}` field must render
/// exactly as before this feature — no `#[encrypted]` attribute leaks into
/// the ordinary path.
#[test]
fn model_file_without_encrypted_field_emits_no_attribute() {
    let fields = crate::generate::dsl::parse_fields(&[
        "title:String".into(),
        "body:Text".into(),
        "published:bool".into(),
    ])
    .unwrap();
    let model = render_model_file_for_test("Post", "posts", &fields);
    assert!(
        !model.contains("#[encrypted"),
        "no encryption declared, so no attribute should render; got:\n{model}"
    );
}

/// AC7: `{encrypted}` emits a bare `#[encrypted]` and
/// `{encrypted:deterministic}` emits `#[encrypted(deterministic)]`, on a
/// plain `String` model field (the macro's v1 requirement).
#[test]
fn model_file_emits_encrypted_attributes_for_both_modes() {
    let fields = crate::generate::dsl::parse_fields(&[
        "api_token:String{encrypted}".into(),
        "email:String{encrypted:deterministic}".into(),
        "username:String".into(),
    ])
    .unwrap();
    let model = render_model_file_for_test("Account", "accounts", &fields);
    assert!(
        model.contains("    #[encrypted]\n    pub api_token: String,"),
        "randomized column must carry a bare `#[encrypted]`; got:\n{model}"
    );
    assert!(
        model.contains("    #[encrypted(deterministic)]\n    pub email: String,"),
        "deterministic column must carry the mode; got:\n{model}"
    );
    assert!(
        model.contains("    pub username: String,"),
        "plain column must be untouched; got:\n{model}"
    );
    assert!(
        !model.contains("#[encrypted]\n    pub username"),
        "plain column must not pick up the attribute; got:\n{model}"
    );
}

/// The attribute composes with the `{…}` validation fan-out: both land on
/// the same field, and the field stays a plain `String`.
#[test]
fn model_file_emits_encrypted_alongside_validation_attributes() {
    // Goes through the real plan (not `render_model_file_for_test`) because
    // the `{…}` validation fan-out is applied by `parse_model_metadata`.
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Account",
        &["email:String{encrypted:deterministic,max=254,email}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/account.rs")).unwrap();
    assert!(
        model.contains("#[validate(length(max = 254))]"),
        "got:\n{model}"
    );
    assert!(model.contains("#[validate(email)]"), "got:\n{model}");
    assert!(
        model.contains("#[encrypted(deterministic)]"),
        "got:\n{model}"
    );
    assert!(model.contains("pub email: String,"), "got:\n{model}");
}

/// AC4: the generated migration column is unbounded `TEXT` — sized for the
/// base64 ciphertext envelope, never a plaintext-width type — and the
/// migration says so, so whoever reads the SQL later knows why.
#[test]
fn encrypted_column_migration_is_text_with_envelope_comment() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Account",
        &[
            "username:String".into(),
            "api_token:String{encrypted}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_accounts/up.sql"),
    )
    .unwrap();
    assert!(up.contains("api_token TEXT NOT NULL"), "up.sql: {up}");
    // The comment is SQL-comment-only: nothing but comments precede
    // `CREATE TABLE`, so the DDL itself is unchanged.
    let (head, _) = up
        .split_once("CREATE TABLE")
        .unwrap_or_else(|| panic!("up.sql: {up}"));
    assert!(
        head.lines()
            .all(|l| l.trim().is_empty() || l.trim_start().starts_with("--")),
        "only comments may precede CREATE TABLE: {up}"
    );
    assert!(
        head.contains("api_token"),
        "migration must name the encrypted column in a comment: {up}"
    );
    assert!(
        head.contains("base64") && head.contains("envelope"),
        "migration comment must explain the ciphertext envelope sizing: {up}"
    );
    assert!(
        head.contains("VARCHAR"),
        "migration comment must warn against narrowing to a bounded type: {up}"
    );
}

/// A model with no encrypted column keeps a byte-identical migration —
/// no stray comment block leaks into the ordinary path.
#[test]
fn unencrypted_model_migration_has_no_encryption_comment() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260427000000_create_posts/up.sql"),
    )
    .unwrap();
    assert!(!up.contains("envelope"), "up.sql: {up}");
    assert!(up.starts_with("CREATE TABLE posts ("), "up.sql: {up}");
}

/// AC6 (flag half): `--unique` reaches the same broken state as `:unique`,
/// so the guard must run after `apply_unique_flags`.
#[test]
fn unique_flag_on_randomized_encrypted_field_is_rejected() {
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Account",
        &["api_token:String{encrypted}".into()],
        "20260427000000",
        &ModelOptions {
            uniques: vec!["api_token".into()],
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

/// `--unique` on a DETERMINISTIC encrypted column is the supported path.
#[test]
fn unique_flag_on_deterministic_encrypted_field_is_allowed() {
    let tmp = project();
    let plan = plan_model_with_options(
        tmp.path(),
        "Account",
        &["email:String{encrypted:deterministic}".into()],
        "20260427000000",
        &ModelOptions {
            uniques: vec!["email".into()],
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
    assert!(up.contains("CREATE UNIQUE INDEX"), "up.sql: {up}");
}

/// R6: `#[searchable]` + `#[encrypted]` is a hard `#[model]` macro error
/// (full-text search would index ciphertext). Reject at generate time with
/// the same explanation instead of emitting uncompilable code.
#[test]
fn searchable_flag_on_encrypted_field_is_rejected() {
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Account",
        &["notes:Text{encrypted}".into()],
        "20260427000000",
        &ModelOptions {
            searchable: vec!["notes".into()],
            ..ModelOptions::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("notes"), "must name the field: {msg}");
    assert!(
        msg.contains("encrypted") && msg.contains("searchable"),
        "must name both sides of the conflict: {msg}"
    );
}

/// R7: `#[default]` + `#[encrypted]` is a hard `#[model]` macro error (a
/// defaulted column bypasses the encrypting insert path, so the column
/// would hold an unencrypted value the decrypting reader then rejects).
#[test]
fn default_flag_on_encrypted_field_is_rejected() {
    let tmp = project();
    let err = plan_model_with_options(
        tmp.path(),
        "Account",
        &["api_token:String{encrypted}".into()],
        "20260427000000",
        &ModelOptions {
            defaults: vec!["api_token=none".into()],
            ..ModelOptions::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("api_token"), "must name the field: {msg}");
    assert!(msg.contains("encrypted"), "must name the conflict: {msg}");
}

/// R12: the generated app boots but every encrypted read/write fails until
/// key material exists, so the generator must say so — naming the command
/// and the exact credential paths, and only mentioning `deterministic_key`
/// when a deterministic column was actually declared.
#[test]
fn encrypted_model_warns_about_missing_key_material() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Account",
        &["api_token:String{encrypted}".into()],
        "20260427000000",
    )
    .unwrap();
    let warning = plan
        .warnings
        .iter()
        .find(|w| w.contains("encrypt"))
        .unwrap_or_else(|| panic!("expected an encryption warning; got {:?}", plan.warnings));
    assert!(
        warning.contains("autumn credentials edit"),
        "warning must name the command: {warning}"
    );
    assert!(
        warning.contains("active_record_encryption.primary_key"),
        "warning must name the credential: {warning}"
    );
    assert!(
        !warning.contains("deterministic_key"),
        "a randomized-only model needs no deterministic key: {warning}"
    );
}

#[test]
fn deterministic_encrypted_model_warns_about_the_deterministic_key() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Account",
        &["email:String{encrypted:deterministic}".into()],
        "20260427000000",
    )
    .unwrap();
    let warning = plan
        .warnings
        .iter()
        .find(|w| w.contains("encrypt"))
        .unwrap_or_else(|| panic!("expected an encryption warning; got {:?}", plan.warnings));
    assert!(
        warning.contains("deterministic_key"),
        "a deterministic column needs the deterministic key: {warning}"
    );
}

#[test]
fn unencrypted_model_emits_no_encryption_warning() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["title:String".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(
        !plan.warnings.iter().any(|w| w.contains("encrypt")),
        "got: {:?}",
        plan.warnings
    );
}

#[test]
fn model_file_enum_impls_display_fromstr_tosql_fromsql() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Post",
        &["status:enum{draft,published}".into()],
        "20260427000000",
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(
        model.contains("impl std::fmt::Display for Status"),
        "got:\n{model}"
    );
    assert!(
        model.contains("impl std::str::FromStr for Status"),
        "got:\n{model}"
    );
    assert!(
        model.contains("must be one of draft, published"),
        "got:\n{model}"
    );
    assert!(
        model.contains(
            "impl diesel::serialize::ToSql<diesel::sql_types::Text, diesel::pg::Pg> for Status"
        ),
        "got:\n{model}"
    );
    assert!(
        model.contains(
            "impl diesel::deserialize::FromSql<diesel::sql_types::Text, diesel::pg::Pg> for Status"
        ),
        "got:\n{model}"
    );
    assert!(model.contains("const VARIANTS"), "got:\n{model}");
    assert!(model.contains("pub const fn as_str"), "got:\n{model}");
}

#[test]
fn enum_field_name_colliding_with_model_name_is_rejected() {
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Status",
        &["status:enum{draft,published}".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
    assert!(err.to_string().contains("Status"), "got: {err}");
}

#[test]
fn enum_field_name_colliding_with_generated_companion_type_is_rejected() {
    // On model `Field`, `field:enum{a,b}` would generate `pub enum Field`, the model's own
    // name.
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Field",
        &["field:enum{a,b}".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
}

#[test]
fn enum_field_name_colliding_with_preload_associations_or_factory_is_rejected() {
    // `#[model]` always emits `{Pascal}Preload`, `{Pascal}Associations` and
    // `{Pascal}Factory`, even for a model with no associations.
    for field_name in ["post_preload", "post_associations", "post_factory"] {
        let tmp = project();
        let err = plan_model(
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
fn two_enum_fields_colliding_with_each_other_are_rejected() {
    // `pascal()` is not injective: `in_review` and `in__review` both give `InReview`, which
    // would be emitted twice.
    let tmp = project();
    let err = plan_model(
        tmp.path(),
        "Post",
        &["in_review:enum{a,b}".into(), "in__review:enum{c,d}".into()],
        "20260427000000",
    )
    .unwrap_err();
    assert!(matches!(err, GenerateError::InvalidField { .. }));
}

#[test]
fn distinct_enum_fields_with_non_colliding_names_are_accepted() {
    let tmp = project();
    plan_model(
        tmp.path(),
        "Post",
        &[
            "status:enum{draft,published}".into(),
            "priority:enum{low,high}".into(),
        ],
        "20260427000000",
    )
    .unwrap();
}

#[test]
fn enum_field_name_shadowing_prelude_type_is_rejected() {
    // An enum named after a prelude type shadows it in the whole model file, and in the
    // scaffold routes file that imports it. `into` is listed because `render_enum_decl`'s
    // `FromSql` impl calls the unqualified `Into::into`.
    for field_name in ["string", "vec", "option", "result", "box", "into"] {
        let tmp = project();
        let err = plan_model(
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
