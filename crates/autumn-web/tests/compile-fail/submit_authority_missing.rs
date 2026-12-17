//! A `Valid<Json<T>>` input with no `#[input(submit = …)]` does not build.

use autumn_web::prelude::*;

#[derive(serde::Deserialize, validator::Validate)]
pub struct SignUp {
    pub email: String,
}

#[post("/signup")]
#[public]
async fn sign_up(Valid(Json(_input)): Valid<Json<SignUp>>) -> &'static str {
    "ok"
}

fn main() {
    let _ = routes![sign_up];
}
