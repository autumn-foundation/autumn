// `#[patch_input]` finds fields by the type name `Patch`, so a type alias is
// not seen. A struct with no `Patch<T>` field is refused.
use autumn_web::hooks::Patch;
use autumn_web::patch_input;

type MaybeTitle = Patch<String>;

#[patch_input]
#[derive(serde::Deserialize)]
pub struct EditPost {
    pub title: MaybeTitle,
}

fn main() {}
