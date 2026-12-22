//! Enum field types and the state machine attribute.

use super::*;

// ── enum field: generated Rust type (issue #1030) ───────────────────────

#[test]
fn model_file_declares_enum_type() {
    let tmp = project();
    let plan = plan_model(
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

    let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
    assert!(model.contains("pub enum Status"), "got:\n{model}");
    assert!(
        model.contains("#[diesel(sql_type = diesel::sql_types::Text)]"),
        "got:\n{model}"
    );
    assert!(
        model.contains("diesel::expression::AsExpression"),
        "got:\n{model}"
    );
    assert!(
        model.contains("diesel::deserialize::FromSqlRow"),
        "got:\n{model}"
    );
    assert!(
        model.contains("#[serde(rename = \"draft\")]"),
        "got:\n{model}"
    );
    assert!(
        model.contains("#[serde(rename = \"published\")]"),
        "got:\n{model}"
    );
    assert!(
        model.contains("#[serde(rename = \"archived\")]"),
        "got:\n{model}"
    );
    assert!(model.contains("Draft,"), "got:\n{model}");
    assert!(model.contains("Published,"), "got:\n{model}");
    assert!(model.contains("Archived,"), "got:\n{model}");
    assert!(model.contains("pub status: Status,"), "got:\n{model}");
}

// ── state machine field emission (issue #1326) ──────────────────────────

/// AC5: a model with no state-machine field must render exactly as before
/// this feature — no `#[state_machine]` attribute leaks into the no-SM path.
/// (The unchanged pre-existing golden/model tests are the primary
/// byte-identical proof; this is the explicit no-leak assertion.)
#[test]
fn model_file_without_state_machine_emits_no_attribute() {
    let fields = crate::generate::dsl::parse_fields(&[
        "title:String".into(),
        "body:Text".into(),
        "published:bool".into(),
    ])
    .unwrap();
    let model = render_model_file_for_test("Post", "posts", &fields);
    assert!(
        !model.contains("#[state_machine"),
        "no state machine declared, so no attribute should render; got:\n{model}"
    );
}

/// A `:states(…)` field renders a `#[state_machine(transitions(…))]`
/// attribute in the exact grammar the `autumn_web::model` macro accepts
/// (bare-ident states, an optional `: \"guard\"` string), on a `String` field.
#[test]
fn model_file_emits_state_machine_attribute() {
    let fields = crate::generate::dsl::parse_fields(&[
        "status:String:states(draft -> published: can_publish, published -> archived)".into(),
    ])
    .unwrap();
    let model = render_model_file_for_test("Page", "pages", &fields);
    assert!(
        model.contains(
            "#[state_machine(transitions(draft -> published: \"can_publish\", \
                 published -> archived))]"
        ),
        "got:\n{model}"
    );
    assert!(model.contains("pub status: String,"), "got:\n{model}");
}
