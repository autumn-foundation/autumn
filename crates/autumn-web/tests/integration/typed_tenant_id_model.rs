//! A `#[model]` may declare `tenant_id: TenantId` (ADR 0057, stage 3b).
//!
//! Each repository below turns on one generated path that reads or writes
//! the tenant field: hooks, version history, the ledger, full-text search
//! and a nullable tenant column. The file compiles only if every path
//! accepts the typed field. `sqlite_typed_tenant_id` runs the CRUD surface.

use autumn_web::tenancy::TenantId;
use autumn_web::time::civil;

mod schema {
    autumn_web::reexports::diesel::table! {
        tt_hooked (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_versioned (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_ledgered (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Text,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_searched (id) {
            id -> Int8,
            title -> Text,
            tenant_id -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_optional (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Nullable<Text>,
        }
    }
}

use schema::{tt_hooked, tt_ledgered, tt_optional, tt_searched, tt_versioned};

#[autumn_web::model(table = "tt_hooked")]
pub struct TtHooked {
    #[id]
    pub id: i64,
    pub body: String,
    #[default]
    pub tenant_id: TenantId,
}

// Only the generated repository names this type, and no test here builds
// that repository: the test checks that the hooked code compiles.
#[allow(dead_code)]
#[derive(Clone, Default)]
pub struct TtHooks;

impl autumn_web::hooks::MutationHooks for TtHooks {
    type Model = TtHooked;
    type NewModel = NewTtHooked;
    type UpdateModel = UpdateTtHooked;
}

#[autumn_web::repository(TtHooked, table = "tt_hooked", tenant_scoped, hooks = TtHooks)]
pub trait TtHookedRepository {}

#[autumn_web::model(table = "tt_versioned")]
pub struct TtVersioned {
    #[id]
    pub id: i64,
    pub body: String,
    #[default]
    pub tenant_id: TenantId,
}

#[autumn_web::repository(TtVersioned, table = "tt_versioned", tenant_scoped, versioned = true)]
pub trait TtVersionedRepository {}

#[autumn_web::model(table = "tt_ledgered")]
pub struct TtLedgered {
    #[id]
    pub id: i64,
    pub body: String,
    pub tenant_id: TenantId,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(
    TtLedgered,
    table = "tt_ledgered",
    tenant_scoped,
    soft_delete,
    ledgered = true
)]
pub trait TtLedgeredRepository {}

#[autumn_web::model(table = "tt_searched")]
#[searchable(language = "english")]
pub struct TtSearched {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
    #[default]
    pub tenant_id: TenantId,
}

#[autumn_web::repository(TtSearched, table = "tt_searched", tenant_scoped, searchable)]
pub trait TtSearchedRepository {}

#[autumn_web::model(table = "tt_optional")]
pub struct TtOptional {
    #[id]
    pub id: i64,
    pub body: String,
    #[default]
    pub tenant_id: Option<TenantId>,
}

#[autumn_web::repository(TtOptional, table = "tt_optional", tenant_scoped)]
pub trait TtOptionalRepository {}

#[test]
fn a_typed_tenant_field_round_trips_through_serde() {
    let row = TtHooked {
        id: 1,
        body: "b".to_owned(),
        tenant_id: TenantId::new("acme"),
    };
    let json = serde_json::to_value(&row).expect("serialize");
    assert_eq!(json["tenant_id"], "acme");
    let back: TtHooked = serde_json::from_value(json).expect("deserialize");
    assert_eq!(back.tenant_id, "acme");
}
