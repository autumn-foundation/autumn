use autumn_web::db::prelude::*;
use autumn_web::model;

diesel::table! {
    posts (id) {
        id -> BigInt,
        votes -> BigInt,
    }
}

#[model]
pub struct Post {
    #[id]
    pub id: i64,
    pub votes: i64,
}

fn main() {
    // `votes` is an integer column. A `&str` does not compare with it.
    let _ = Post::votes.eq("many");
}
