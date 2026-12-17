//! `submit = unchecked` without a reason does not build.

use autumn_web::prelude::*;

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = unchecked)]
pub struct Hook {
    pub event: String,
}

fn main() {}
