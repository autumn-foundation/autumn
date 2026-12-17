// `#[patch_input]` below `#[derive]` is refused: the derive already ran on
// the struct without the serde attributes.
use autumn_web::hooks::Patch;
use autumn_web::patch_input;

#[derive(serde::Deserialize)]
#[patch_input]
pub struct EditPost {
    pub title: Patch<String>,
}

fn main() {}
