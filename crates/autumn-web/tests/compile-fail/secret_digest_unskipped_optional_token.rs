//! An `Option<TokenDigest>` field in a `#[model]` must be `#[private]` too.

diesel::table! {
    users (id) {
        id -> Integer,
        reset_token_digest -> Nullable<Text>,
    }
}

#[autumn_web::model(table = "users")]
pub struct User {
    pub id: i32,
    pub reset_token_digest: Option<autumn_web::auth::TokenDigest>,
}

fn main() {}
