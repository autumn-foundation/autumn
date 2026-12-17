//! A `secured("admin")` input on a `#[public]` route does not build.

use autumn_web::prelude::*;

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = secured("admin"))]
pub struct UpdateUserRole {
    pub role: String,
}

#[post("/users/{id}/role")]
#[public]
async fn update_role(Valid(Json(_input)): Valid<Json<UpdateUserRole>>) -> &'static str {
    "ok"
}

fn main() {
    let _ = routes![update_role];
}
