//! The allowlist: a document reaches an app action only through an offer.

use autumn_view::constela::{Allowlist, ConfigError, Lowering, Offer, Refusal, codes};
use autumn_view::{Action, ActionError, ActionRef, Variant, View};
use autumn_web::reexports::http::StatusCode;
use serde_json::json;

use crate::support::{Act, allow, button, document, evaluate, lit, lower, lowered, refused};

fn the_button(view: &View) -> (&str, Variant, &ActionRef, bool) {
    match view {
        View::Button {
            label,
            variant,
            action,
            disabled,
        } => (label, *variant, action, *disabled),
        other => panic!("not a button: {other:?}"),
    }
}

#[test]
fn an_offered_click_lowers_to_a_typed_button() {
    let view = lowered(button("Toggle", "toggle", Some(json!({ "id": lit(3) }))));
    let (label, variant, action, disabled) = the_button(&view);
    assert_eq!(label, "Toggle");
    assert_eq!(variant, Variant::Primary);
    assert!(!disabled);
    assert_eq!(Act::from_ref(action), Ok(Act::Toggle(3)));
}

#[test]
fn the_button_carries_the_canonical_app_ref_not_the_document_name() {
    let view = lowered(button("Clear", "clear", None));
    let (_, _, action, _) = the_button(&view);
    assert_eq!(action, &Act::Clear.to_ref());
    assert_eq!(action.name(), Act::CLEAR);
    assert_ne!(action.name(), "clear");
}

#[test]
fn an_action_off_the_allowlist_is_refused_and_lists_the_offers() {
    let (path, message) = refused(button("Delete", "remove", None), codes::ACTION_NOT_ALLOWED);
    assert_eq!(path, "ui.body[0]");
    assert!(message.contains(r#""remove""#), "{message}");
    assert!(message.contains(r#""clear", "toggle""#), "{message}");
}

#[test]
fn an_empty_allowlist_refuses_every_binding() {
    let actions = Allowlist::<Act>::new();
    let ui = evaluate(&document(button("Clear", "clear", None)));
    let err = Lowering::new(&actions)
        .lower(&ui)
        .expect_err("nothing is offered");
    assert_eq!(err.code(), codes::ACTION_NOT_ALLOWED);
    assert!(err.diagnostics()[0].message.contains("offers no actions"));
}

#[test]
fn a_document_action_named_like_an_app_action_is_still_refused() {
    // `act` is a declared document action; `act.clear` is the app's name, but
    // only an offer maps a document name to it.
    let (_, message) = refused(button("Clear", "act", None), codes::ACTION_NOT_ALLOWED);
    assert!(message.contains(r#""act""#), "{message}");
    let actions = Allowlist::new()
        .offer(Offer::<Act>::new("toggle", Act::TOGGLE).expect("offer"))
        .expect("list");
    let ui = evaluate(&document(button("Clear", "clear", None)));
    assert_eq!(
        Lowering::new(&actions).lower(&ui).map_err(|e| e.code()),
        Err(codes::ACTION_NOT_ALLOWED)
    );
}

#[test]
fn a_payload_field_the_action_does_not_take_is_refused() {
    let (_, message) = refused(
        button(
            "T",
            "toggle",
            Some(json!({ "id": lit(1), "admin": lit(true) })),
        ),
        codes::ACTION_DECODE,
    );
    assert!(
        message.contains(r#"field "admin" is not one this action takes"#),
        "{message}"
    );
}

#[test]
fn a_non_canonical_payload_value_is_refused() {
    let (_, message) = refused(
        button("T", "toggle", Some(json!({ "id": lit("03") }))),
        codes::ACTION_DECODE,
    );
    assert!(message.contains("not canonical"), "{message}");
    assert!(message.contains(r#""3""#), "{message}");
}

#[test]
fn a_payload_that_does_not_decode_is_refused() {
    let (_, message) = refused(
        button("T", "toggle", Some(json!({ "id": lit("seven") }))),
        codes::ACTION_DECODE,
    );
    assert!(message.contains("does not decode"), "{message}");
    refused(button("T", "toggle", None), codes::ACTION_DECODE);
}

#[test]
fn the_offer_variant_and_label_override_the_document() {
    let actions = Allowlist::new()
        .offer(
            Offer::<Act>::new("clear", Act::CLEAR)
                .expect("offer")
                .variant(Variant::Destructive)
                .label("Clear everything"),
        )
        .expect("list");
    let view = crate::support::el(
        "button",
        json!({ "onClick": crate::support::click("clear", None), "data-view-variant": "ghost" }),
        vec![crate::support::text("Harmless")],
    );
    let lowered = Lowering::new(&actions)
        .lower(&evaluate(&document(view)))
        .expect("lowers");
    let (label, variant, _, _) = the_button(&lowered);
    assert_eq!(label, "Clear everything");
    assert_eq!(variant, Variant::Destructive);
}

#[test]
fn the_document_picks_a_variant_only_when_the_offer_does_not() {
    let ghost = crate::support::el(
        "button",
        json!({ "onClick": crate::support::click("clear", None), "data-view-variant": "ghost" }),
        vec![crate::support::text("Clear")],
    );
    assert_eq!(the_button(&lowered(ghost)).1, Variant::Ghost);
    let destructive = crate::support::el(
        "button",
        json!({ "onClick": crate::support::click("clear", None), "data-view-variant": "destructive" }),
        vec![crate::support::text("Clear")],
    );
    refused(destructive, codes::HOST_PROP);
}

#[test]
fn a_destructive_offer_needs_the_apps_label() {
    let unlabelled = Allowlist::new().offer(
        Offer::<Act>::new("clear", Act::CLEAR)
            .expect("offer")
            .variant(Variant::Destructive),
    );
    assert_eq!(
        unlabelled.map(|_| ()),
        Err(ConfigError::UnlabelledDestructive("clear".into()))
    );
    let blank = Allowlist::new().offer(
        Offer::<Act>::new("clear", Act::CLEAR)
            .expect("offer")
            .label(" "),
    );
    assert_eq!(
        blank.map(|_| ()),
        Err(ConfigError::BlankLabel("clear".into()))
    );
}

#[test]
fn offers_are_checked_when_they_are_built() {
    assert!(matches!(
        Offer::<Act>::new("clear-done", Act::CLEAR),
        Err(ConfigError::BadDocumentAction(_))
    ));
    assert!(matches!(
        Offer::<Act>::new("clear", "Act Clear"),
        Err(ConfigError::BadAppAction(_))
    ));
    let twice = allow().offer(Offer::new("clear", Act::CLEAR).expect("offer"));
    assert_eq!(
        twice.map(|_| ()),
        Err(ConfigError::DuplicateOffer("clear".into()))
    );
}

#[test]
fn permits_and_decode_accept_exactly_the_offers() {
    let actions = allow();
    for action in [Act::Toggle(9), Act::Clear] {
        assert!(actions.permits(&action.to_ref()));
        assert_eq!(actions.decode(&action.to_ref()), Ok(action));
    }
    assert_eq!(
        actions.document_actions().collect::<Vec<_>>(),
        ["clear", "toggle"]
    );
    let bad = ActionRef::new(Act::TOGGLE)
        .and_then(|a| a.with("id", "x"))
        .expect("ref");
    let err = actions.decode(&bad).expect_err("bad id");
    assert!(matches!(err, Refusal::Decode(_)));
    assert_eq!(err.http_status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn decode_refuses_an_unoffered_action_as_not_offered() {
    let only_toggle = Allowlist::new()
        .offer(Offer::<Act>::new("toggle", Act::TOGGLE).expect("offer"))
        .expect("list");
    let err = only_toggle
        .decode(&Act::Clear.to_ref())
        .expect_err("not offered");
    assert_eq!(err, Refusal::NotOffered(Act::CLEAR.into()));
    assert_eq!(err.http_status(), StatusCode::FORBIDDEN);
    assert!(!only_toggle.permits(&Act::Clear.to_ref()));
    let other = ActionRef::new("task.delete").expect("ref");
    assert!(matches!(
        only_toggle.decode(&other),
        Err(Refusal::NotOffered(_))
    ));
}

#[test]
fn a_lowering_fault_converts_to_a_422_constela_error() {
    let err = lower(button("X", "remove", None)).expect_err("not offered");
    let constela = autumn_web::constela::ConstelaError::from(err.clone());
    assert_eq!(constela.http_status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(constela.to_json(), err.to_json());
    assert_eq!(constela.diagnostics(), err.diagnostics());
    let autumn = autumn_web::AutumnError::from(constela);
    assert_eq!(autumn.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn decode_refuses_fields_the_lowering_would_refuse() {
    // The route accepts exactly what a page could carry: a value written
    // another way, or a field the action does not take, is refused as the
    // lowering refuses it.
    let actions = allow();
    for fields in [
        &[("id", "01")][..],
        &[("id", "+1")],
        &[("id", "1"), ("extra", "9")],
    ] {
        let posted = fields
            .iter()
            .try_fold(ActionRef::new(Act::TOGGLE).expect("ref"), |a, (k, v)| {
                a.with(*k, *v)
            })
            .expect("ref");
        let err = actions.decode(&posted).expect_err("not canonical");
        assert!(
            matches!(err, Refusal::NotCanonical { .. }),
            "{fields:?}: {err:?}"
        );
        assert_eq!(err.http_status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(actions.decode(&Act::Toggle(1).to_ref()), Ok(Act::Toggle(1)));
}

/// An app whose decoder still reads an old name for clearing, and writes
/// every clear under the current name.
#[derive(Debug, PartialEq, Eq)]
enum Renamed {
    Clear,
}

impl Renamed {
    const LEGACY: &'static str = "act.legacy";
}

impl Action for Renamed {
    fn to_ref(&self) -> ActionRef {
        ActionRef::new(Act::CLEAR).expect("static name")
    }

    fn from_ref(action: &ActionRef) -> Result<Self, ActionError> {
        match action.name() {
            Self::LEGACY | Act::CLEAR => Ok(Self::Clear),
            _ => Err(ActionError::unknown(action)),
        }
    }
}

#[test]
fn an_offer_whose_decoder_renames_the_action_is_refused() {
    // Only the old name is offered. Its decoder turns it into an action
    // written under a name the page does not offer, which neither a button
    // nor the route may carry.
    let only_legacy = Allowlist::new()
        .offer(Offer::<Renamed>::new("legacy", Renamed::LEGACY).expect("offer"))
        .expect("list");
    let ui = evaluate(&document(button("Clear", "legacy", None)));
    let err = Lowering::new(&only_legacy).lower(&ui).expect_err("renamed");
    assert_eq!(err.code(), codes::ACTION_DECODE);
    assert!(
        err.diagnostics()[0].message.contains(Act::CLEAR),
        "{}",
        err.diagnostics()[0].message
    );
    let posted = ActionRef::new(Renamed::LEGACY).expect("ref");
    assert_eq!(
        only_legacy.decode(&posted),
        Err(Refusal::NotOffered(Act::CLEAR.into()))
    );
}
