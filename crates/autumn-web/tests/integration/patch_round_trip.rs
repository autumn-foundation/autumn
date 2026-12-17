//! `Patch<T>` survives a serialize and deserialize round trip.
//!
//! `Unchanged` must stay `Unchanged`: it is absent on the wire. `Clear` must
//! stay `Clear`: it is `null` on the wire. `Set(None)` also writes `null`, so
//! it comes back as `Clear`. This applies to the `UpdateX` that `#[model]`
//! generates and to a hand-written `#[patch_input]` struct.

#![cfg(feature = "db")]

use autumn_web::hooks::Patch;
use autumn_web::patch_input;
use serde::{Deserialize, Serialize};
use serde_json::json;

mod schema {
    autumn_web::reexports::diesel::table! {
        patch_rt_posts (id) {
            id -> Int8,
            title -> Text,
            body -> Nullable<Text>,
            views -> Int4,
            version -> Int4,
        }
    }
}

use schema::patch_rt_posts;

#[autumn_web::model(table = "patch_rt_posts")]
pub struct PatchRtPost {
    #[id]
    pub id: i64,
    pub title: String,
    pub body: Option<String>,
    pub views: i32,
    #[lock_version]
    pub version: i32,
}

fn round_trip<T: Serialize + for<'de> Deserialize<'de>>(value: &T) -> (serde_json::Value, T) {
    let wire = serde_json::to_value(value).expect("serialize");
    let back = serde_json::from_value(wire.clone()).expect("deserialize");
    (wire, back)
}

// ── Generated `UpdateX` ───────────────────────────────────────────────

#[test]
fn update_round_trip_keeps_untouched_fields_unchanged() {
    let update = UpdatePatchRtPost {
        title: Patch::Set("x".into()),
        version: 3,
        ..Default::default()
    };
    let (wire, back) = round_trip(&update);
    assert_eq!(wire, json!({ "title": "x", "version": 3 }));
    assert_eq!(back.title, Patch::Set("x".into()));
    assert_eq!(back.body, Patch::Unchanged);
    assert_eq!(back.views, Patch::Unchanged);
    assert_eq!(back.version, 3);
}

#[test]
fn update_clear_round_trips_as_null_and_clear() {
    let update = UpdatePatchRtPost {
        body: Patch::Clear,
        ..Default::default()
    };
    let (wire, back) = round_trip(&update);
    assert_eq!(wire, json!({ "body": null, "version": 0 }));
    assert_eq!(back.body, Patch::Clear);
    assert_eq!(back.title, Patch::Unchanged);
    assert_eq!(back.views, Patch::Unchanged);
}

/// `Set(None)` writes `null`, so it comes back as `Clear`. Both write NULL.
#[test]
fn update_set_none_comes_back_as_clear() {
    let update = UpdatePatchRtPost {
        body: Patch::Set(None),
        ..Default::default()
    };
    let (wire, back) = round_trip(&update);
    assert_eq!(wire, json!({ "body": null, "version": 0 }));
    assert_eq!(back.body, Patch::Clear);
    assert_eq!(update.__to_changeset().body, Some(None));
    assert_eq!(back.__to_changeset().body, Some(None));
}

#[test]
fn update_all_unchanged_writes_only_the_lock_version() {
    let (wire, back) = round_trip(&UpdatePatchRtPost::default());
    assert_eq!(wire, json!({ "version": 0 }));
    assert_eq!(back.title, Patch::Unchanged);
    assert_eq!(back.body, Patch::Unchanged);
    assert_eq!(back.views, Patch::Unchanged);
}

// ── Hand-written `#[patch_input]` structs ─────────────────────────────

#[patch_input]
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct EditPost {
    title: Patch<String>,
    summary: Patch<Option<String>>,
    tag: String,
}

#[test]
fn patch_input_omitted_field_is_unchanged() {
    let edit: EditPost =
        serde_json::from_value(json!({ "title": "x", "tag": "t" })).expect("deserialize");
    assert_eq!(edit.title, Patch::Set("x".into()));
    assert_eq!(edit.summary, Patch::Unchanged);
}

#[test]
fn patch_input_null_is_clear() {
    let edit: EditPost =
        serde_json::from_value(json!({ "summary": null, "tag": "t" })).expect("deserialize");
    assert_eq!(edit.summary, Patch::Clear);
    assert_eq!(edit.title, Patch::Unchanged);
}

#[test]
fn patch_input_round_trip_keeps_all_three_states() {
    let edit = EditPost {
        title: Patch::Set("x".into()),
        summary: Patch::Clear,
        tag: "t".into(),
    };
    let (wire, back) = round_trip(&edit);
    assert_eq!(wire, json!({ "title": "x", "summary": null, "tag": "t" }));
    assert_eq!(back, edit);

    let untouched = EditPost {
        tag: "t".into(),
        ..Default::default()
    };
    let (wire, back) = round_trip(&untouched);
    assert_eq!(wire, json!({ "tag": "t" }));
    assert_eq!(back, untouched);
}

#[test]
fn patch_input_plain_field_stays_required() {
    let err = serde_json::from_value::<EditPost>(json!({ "title": "x" }))
        .expect_err("a plain field is not given a default");
    assert!(err.to_string().contains("missing field `tag`"), "{err}");
}

/// Without `default`, serde reads an omitted `Patch<T>` field as `null`, so
/// it decodes as `Clear`. This is the hazard that `#[patch_input]` removes.
#[derive(Debug, Deserialize)]
struct EditWithoutDefault {
    title: Patch<String>,
}

#[test]
fn omitted_field_without_default_decodes_as_clear() {
    let edit: EditWithoutDefault = serde_json::from_value(json!({})).expect("deserialize");
    assert_eq!(edit.title, Patch::Clear);
}

/// A field that already has `default` compiles: the macro does not add a
/// second one.
#[patch_input]
#[derive(Debug, Serialize, Deserialize)]
struct EditWithDefault<T> {
    #[serde(default, rename = "t")]
    title: Patch<T>,
}

#[test]
fn patch_input_keeps_existing_attributes_on_generic_struct() {
    let edit: EditWithDefault<u8> = serde_json::from_value(json!({})).expect("deserialize");
    assert_eq!(edit.title, Patch::Unchanged);
    let wire = serde_json::to_value(EditWithDefault {
        title: Patch::Set(7_u8),
    })
    .expect("serialize");
    assert_eq!(wire, json!({ "t": 7 }));
}
