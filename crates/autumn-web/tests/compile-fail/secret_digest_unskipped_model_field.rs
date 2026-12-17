//! A `#[model]` field of a secret digest type must be `#[private]`.
//! The diagnostic names `#[private]` and points at the field.

diesel::table! {
    users (id) {
        id -> Integer,
        password_digest -> Text,
    }
}

#[autumn_web::model(table = "users")]
pub struct User {
    pub id: i32,
    pub password_digest: autumn_web::auth::PasswordDigest,
}

fn main() {}
