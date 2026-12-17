use crate::schema::bookmarks;
use autumn_web::reexports::diesel::prelude::*;
use autumn_web::tenancy::TenantId;
use serde::{Deserialize, Serialize};
use validator::Validate;

#[derive(Debug, Clone, Queryable, Selectable, Serialize)]
#[diesel(table_name = bookmarks)]
pub struct Bookmark {
    pub id: i64,
    pub tenant_id: TenantId,
    pub url: String,
    pub title: String,
    pub tag: String,
    #[diesel(deserialize_as = autumn_web::db::SqlDateTime)]
    pub created_at: autumn_web::time::civil::DateTime,
}

#[derive(Debug, Clone, Insertable)]
#[diesel(table_name = bookmarks)]
pub struct NewBookmark {
    pub tenant_id: TenantId,
    pub url: String,
    pub title: String,
    pub tag: String,
}

/// The example has no sign-in: any caller with a tenant header may submit.
#[derive(Debug, Deserialize, Validate, autumn_web::Input)]
#[input(submit = public)]
pub struct CreateBookmark {
    #[validate(url)]
    pub url: String,
    #[validate(length(min = 1, max = 200))]
    pub title: String,
    #[serde(default)]
    pub tag: String,
}
