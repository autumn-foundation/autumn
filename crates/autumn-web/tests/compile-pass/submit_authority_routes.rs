//! Inputs whose level the route guard meets build, and the route records
//! each input level in its `ApiDoc`.

use autumn_web::input::{SubmitAuthority, SubmitLevel};
use autumn_web::prelude::*;

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = public)]
pub struct Search {
    pub q: String,
}

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = secured)]
pub struct NewComment {
    pub body: String,
}

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = secured("admin", "editor"))]
pub struct UpdateUserRole {
    pub role: String,
}

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = unchecked, reason = "a layer checks the API token")]
pub struct Ingest {
    pub payload: String,
}

#[derive(Debug, Clone)]
pub struct Note {
    pub id: i64,
}

#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = authorize("update", resource = Note))]
pub struct EditNote {
    pub body: String,
}

pub struct LoadedNote(Note);

// A generic input type with a where clause.
#[derive(serde::Deserialize, validator::Validate, Input)]
#[input(submit = public)]
pub struct Page<T>
where
    T: Default,
{
    #[serde(skip)]
    pub marker: T,
}

// Another crate's `Valid` is not an Autumn input: the route macro does not
// check it.
mod other {
    pub struct Valid<T>(pub T);

    impl<S: Send + Sync, T> autumn_web::reexports::axum::extract::FromRequestParts<S> for Valid<T> {
        type Rejection = std::convert::Infallible;

        async fn from_request_parts(
            _parts: &mut autumn_web::reexports::http::request::Parts,
            _state: &S,
        ) -> Result<Self, Self::Rejection> {
            unimplemented!()
        }
    }
}

impl<S: Send + Sync> autumn_web::reexports::axum::extract::FromRequestParts<S> for LoadedNote {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        _parts: &mut autumn_web::reexports::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(Note { id: 1 }))
    }
}

// A `public` input on a `#[secured]` route.
#[get("/search")]
#[secured]
async fn search(Valid(Query(_q)): Valid<Query<Search>>) -> &'static str {
    "ok"
}

// A `secured` input on a role route.
#[post("/comments")]
#[secured("admin")]
async fn comment(Valid(Json(_c)): Valid<Json<NewComment>>) -> &'static str {
    "ok"
}

// Role subset, route macro outermost.
#[post("/users/{id}/role")]
#[secured("admin")]
async fn role_route_first(Valid(Json(_r)): Valid<Json<UpdateUserRole>>) -> &'static str {
    "ok"
}

// Role subset, guard outermost.
#[secured("editor", "admin")]
#[post("/users/{id}/role2")]
async fn role_guard_first(Valid(Form(_r)): Valid<Form<UpdateUserRole>>) -> &'static str {
    "ok"
}

// `unchecked` builds on an open route.
#[post("/ingest")]
#[public]
async fn ingest(Valid(Json(_i)): Valid<Json<Ingest>>) -> &'static str {
    "ok"
}

// `authorize` needs the same pair on the route.
#[post("/notes/{id}")]
#[authorize("update", resource = Note)]
async fn edit_note(
    LoadedNote(note): LoadedNote,
    Valid(Json(_e)): Valid<Json<EditNote>>,
) -> &'static str {
    let _ = note.id;
    "ok"
}

// A generic input type, and the alias and renamed-import forms.
type SearchQuery = Valid<Query<Search>>;

#[get("/pages")]
async fn pages(Valid(Query(_p)): Valid<Query<Page<u8>>>, Valid(Query(_s)): SearchQuery) -> &'static str {
    "ok"
}

#[post("/foreign")]
#[public]
async fn foreign(other::Valid(_x): other::Valid<Json<UpdateUserRole>>) -> &'static str {
    "ok"
}

fn main() {
    let listed = routes![pages, foreign];
    let names: Vec<&str> = listed
        .iter()
        .flat_map(|r| r.api_doc.inputs.iter())
        .map(|i| i.type_name)
        .collect();
    assert_eq!(names, vec!["Page<u8>", "SearchQuery"]);

    let routes = routes![
        search,
        comment,
        role_route_first,
        role_guard_first,
        ingest,
        edit_note
    ];
    let inputs: Vec<(&str, String)> = routes
        .iter()
        .flat_map(|r| r.api_doc.inputs.iter())
        .map(|i| (i.type_name, i.submit.to_string()))
        .collect();
    assert_eq!(
        inputs,
        vec![
            ("Search", "public".to_owned()),
            ("NewComment", "secured".to_owned()),
            ("UpdateUserRole", r#"secured("admin", "editor")"#.to_owned()),
            ("UpdateUserRole", r#"secured("admin", "editor")"#.to_owned()),
            ("Ingest", "unchecked".to_owned()),
            ("EditNote", r#"authorize("update", resource = Note)"#.to_owned()),
        ]
    );
    assert_eq!(
        <Ingest as SubmitAuthority>::SUBMIT,
        SubmitLevel::Unchecked {
            reason: "a layer checks the API token"
        }
    );
}
