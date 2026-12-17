//! A `#[secured]` route does not meet an `authorize` level, and a misspelt
//! resource does not build.

use autumn_web::prelude::*;

pub struct Note;

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = authorize("update", resource = Note))]
pub struct EditNote {
    pub body: String,
}

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = authorize("update", resource = Noet))]
pub struct Misspelt {
    pub body: String,
}

#[post("/notes/{id}")]
#[secured("admin")]
async fn edit_note(Valid(Json(_e)): Valid<Json<EditNote>>) -> &'static str {
    "ok"
}

fn main() {
    let _ = routes![edit_note];
}
