//! Compile-fail test: `scope = ...` with `api = ...` on a `tenant_scoped`
//! repository, for a model with no `tenant_id` field.
//!
//! The generated list endpoint keeps other tenants' rows out by that field.
//! Without it, the endpoint could not tell whose row it has.

use autumn_web::authorization::{Policy, Scope};

mod schema {
    autumn_web::reexports::diesel::table! {
        no_tenant_field_notes (id) {
            id -> Int8,
            title -> Text,
            tenant_id -> Text,
        }
    }
}

use schema::no_tenant_field_notes;

#[autumn_web::model(table = "no_tenant_field_notes")]
pub struct NoTenantFieldNote {
    #[id]
    pub id: i64,
    pub title: String,
}

pub struct NotePolicy;
impl Policy<NoTenantFieldNote> for NotePolicy {}

pub struct NoteScope;
impl Scope<NoTenantFieldNote> for NoteScope {}

#[autumn_web::repository(
    NoTenantFieldNote,
    table = "no_tenant_field_notes",
    tenant_scoped,
    api = "/api/notes",
    policy = NotePolicy,
    scope = NoteScope
)]
pub trait NoTenantFieldNoteRepository {}

fn main() {}
