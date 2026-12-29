//! One axum handler type for every route.
//!
//! axum instantiates its whole service stack (`HandlerService`,
//! `MapIntoResponse`, `BoxCloneSyncService` and the tower combinators around
//! them) once for each handler *type*, and each `async fn` is a type of its
//! own. An app paid for that stack once per route, in every build. The route
//! macros pass each handler through [`one_handler`] instead, so the stack
//! compiles once per crate. Only the code that differs between handlers, the
//! extractors and the body, still compiles for each.
//!
//! A request pays one more indirect call and no allocation:
//! [`Handler::call`] of an `async fn` already returns a boxed future, which
//! passes through as it is.

use std::future::Future;
use std::pin::Pin;

use axum::extract::Request;
use axum::handler::Handler;
use axum::response::Response;

use crate::state::AppState;

/// The future that axum returns for every `async fn` handler.
type HandlerFuture = Pin<Box<dyn Future<Output = Response> + Send>>;

/// A route handler behind one type. Build it with [`one_handler`].
#[derive(Clone, Copy)]
pub struct OneHandler(&'static (dyn Fn(Request, AppState) -> HandlerFuture + Send + Sync));

// Keeps this type out of the error for a function that is no handler.
#[diagnostic::do_not_recommend]
impl Handler<(), AppState> for OneHandler {
    type Future = HandlerFuture;

    fn call(self, req: Request, state: AppState) -> Self::Future {
        (self.0)(req, state)
    }
}

/// Hides the type of `handler` from axum.
///
/// The route macros call this with the name of an `async fn`. Such a value
/// has no size, so the leaked box allocates nothing.
#[must_use]
pub fn one_handler<H, T>(handler: H) -> OneHandler
where
    H: Handler<T, AppState, Future = HandlerFuture> + Sync,
    T: 'static,
{
    OneHandler(Box::leak(Box::new(move |req, state| {
        handler.clone().call(req, state)
    })))
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::extract::{Json, Path, State};
    use axum::http::{Request, StatusCode};
    use axum::routing::{MethodRouter, get, post};
    use tower::ServiceExt as _;

    use super::*;

    async fn hello() -> &'static str {
        "hello"
    }

    async fn show(State(state): State<AppState>, Path(id): Path<u32>) -> String {
        format!("{} {id}", state.profile())
    }

    async fn echo(Json(value): Json<Vec<u32>>) -> Json<Vec<u32>> {
        Json(value)
    }

    async fn send(route: MethodRouter<AppState>, request: Request<Body>) -> (StatusCode, String) {
        let state = AppState::for_test().with_profile("one");
        let response = Router::new()
            .route("/{id}", route)
            .with_state(state)
            .oneshot(request)
            .await
            .expect("a router is infallible");
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024).await.expect("body");
        (status, String::from_utf8(body.to_vec()).expect("utf-8"))
    }

    fn json(body: &'static str) -> Request<Body> {
        Request::post("/1")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .expect("request")
    }

    #[test]
    fn a_function_handler_takes_no_memory() {
        assert_eq!(size_of_val(&hello), 0);
        assert_eq!(size_of_val(&show), 0);
    }

    #[tokio::test]
    async fn the_extractors_get_the_state_and_the_path() {
        let request = Request::get("/7").body(Body::empty()).expect("request");
        let answer = send(get(one_handler(show)), request).await;
        assert_eq!(answer, (StatusCode::OK, "one 7".to_owned()));
    }

    #[tokio::test]
    async fn the_body_reaches_the_last_extractor() {
        let answer = send(post(one_handler(echo)), json("[1,2]")).await;
        assert_eq!(answer, (StatusCode::OK, "[1,2]".to_owned()));
    }

    #[tokio::test]
    async fn a_rejection_is_the_one_axum_gives() {
        let erased = send(post(one_handler(echo)), json("[")).await;
        let plain = send(post(echo), json("[")).await;
        assert_eq!(erased.0, StatusCode::BAD_REQUEST);
        assert_eq!(erased, plain);
    }

    #[tokio::test]
    async fn each_route_keeps_its_own_handler() {
        let request = || Request::get("/7").body(Body::empty()).expect("request");
        assert_eq!(send(get(one_handler(hello)), request()).await.1, "hello");
        assert_eq!(send(get(one_handler(show)), request()).await.1, "one 7");
    }
}
