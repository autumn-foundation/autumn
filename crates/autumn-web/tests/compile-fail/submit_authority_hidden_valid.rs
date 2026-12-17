//! The route macro checks a `Valid<…>` behind a type alias or a renamed
//! import. A concrete input on a generic handler is checked too.

use autumn_web::Valid as Checked;
use autumn_web::prelude::*;

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = secured("admin"))]
pub struct UpdateUserRole {
    pub role: String,
}

type AdminBody = Valid<Json<UpdateUserRole>>;

#[post("/alias")]
#[public]
async fn alias(Valid(Json(_input)): AdminBody) -> &'static str {
    "ok"
}

#[post("/renamed")]
#[secured]
async fn renamed(Checked(Json(_input)): Checked<Json<UpdateUserRole>>) -> &'static str {
    "ok"
}

fn main() {
    let _ = routes![alias, renamed];
}
