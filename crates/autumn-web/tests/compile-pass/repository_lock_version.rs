// Compile-pass: #[repository] on a model with #[lock_version]
// The generated update() should use optimistic concurrency control.

mod schema {
    autumn_web::reexports::diesel::table! {
        articles (id) {
            id -> Int8,
            title -> Text,
            lock_version -> Int4,
        }
    }
}

use schema::articles;

#[autumn_web::model]
pub struct Article {
    #[id]
    pub id: i64,
    pub title: String,
    #[lock_version]
    pub lock_version: i32,
}

#[autumn_web::repository(Article)]
pub trait ArticleRepository {}

fn assert_update_signature_unchanged() {
    // The update() method keeps its original signature — callers pass the
    // UpdateArticle which now carries lock_version as a required field.
    fn _check<R: ArticleRepository>(repo: &R) {
        let update = UpdateArticle {
            title: autumn_web::hooks::Patch::Set("new".to_string()),
            lock_version: 0,
        };
        let _: std::pin::Pin<Box<dyn std::future::Future<Output = autumn_web::AutumnResult<Article>>>> =
            Box::pin(repo.update(1_i64, &update));
    }
}

fn edit_form(_article: &Article, _conflict: bool) -> autumn_web::prelude::Markup {
    autumn_web::prelude::html! {}
}

/// The conflict handler from `docs/guide/cloud-native.md`, copied verbatim.
/// `optimistic_lock_guide` fails when the guide's copy drifts from this one.
mod guide_conflict_handler {
    use super::{edit_form, PgArticleRepository, UpdateArticle, ArticleRepository};

    // guide:begin
    use autumn_web::prelude::*;
    use autumn_web::RepositoryError;
    use autumn_web::reexports::axum::http::StatusCode;
    use autumn_web::reexports::axum::response::{IntoResponse, Response};

    async fn update_article(
        repo: PgArticleRepository,
        Path(id): Path<i64>,
        Form(input): Form<UpdateArticle>,
    ) -> Response {
        match repo.update(id, &input).await {
            Ok(article) => Redirect::to(&format!("/articles/{}", article.id)).into_response(),
            Err(e) if e.downcast_ref::<RepositoryError>().is_some() => {
                // Someone saved first. Re-read the row and show the form again.
                match repo.find_by_id(id).await {
                    Ok(Some(current)) => (StatusCode::CONFLICT, edit_form(&current, true)).into_response(),
                    Ok(None) => StatusCode::NOT_FOUND.into_response(),
                    Err(e) => e.into_response(),
                }
            }
            Err(e) => e.into_response(),
        }
    }
    // guide:end

    pub fn assert_is_a_handler() {
        let _ = update_article;
    }
}

fn main() {
    assert_update_signature_unchanged();
    guide_conflict_handler::assert_is_a_handler();
}
