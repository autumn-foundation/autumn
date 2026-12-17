//! A `secured("admin")` input on a `#[secured]` route with no role does not
//! build, in both attribute orders.

use autumn_web::prelude::*;

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = secured("admin"))]
pub struct UpdateUserRole {
    pub role: String,
}

#[post("/users/{id}/role")]
#[secured]
async fn route_first(Valid(Json(_input)): Valid<Json<UpdateUserRole>>) -> &'static str {
    "ok"
}

#[secured]
#[post("/users/{id}/role2")]
async fn guard_first(Valid(Form(_input)): Valid<Form<UpdateUserRole>>) -> &'static str {
    "ok"
}

fn main() {
    let _ = routes![route_first, guard_first];
}
