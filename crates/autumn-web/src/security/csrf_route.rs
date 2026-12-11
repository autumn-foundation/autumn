//! `GET /_autumn/csrf`: the request's CSRF token, for a page that has none.
//!
//! An edge page cannot read the `HttpOnly` CSRF cookie, so it renders its
//! token slots empty. `autumn-csrf.js` asks this route for the token and
//! fills them. The [`CsrfLayer`](super::CsrfLayer) runs before the handler:
//! it reuses the cookie's token, or mints one and sets the cookie on this
//! answer, so the token and the cookie always match.
//!
//! A cross-site page cannot read the answer: the browser keeps a cross-origin
//! response from it unless the app's CORS allows that origin with
//! credentials. Such an origin can already send writes the app trusts.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::{CsrfFormField, CsrfToken, CsrfTokenHeader};
use crate::state::AppState;

/// The route's path. See [`autumn_ui::csrf::CSRF_PATH`].
pub const CSRF_PATH: &str = autumn_ui::csrf::CSRF_PATH;

/// The router with the token route. Mounted when `security.csrf.enabled`.
pub fn router() -> axum::Router<AppState> {
    axum::Router::new().route(CSRF_PATH, axum::routing::get(csrf_token_handler))
}

/// The token, the form field and the header name as JSON. `404` with no
/// CSRF layer. Never stored by a cache.
async fn csrf_token_handler(
    token: Option<CsrfToken>,
    field: CsrfFormField,
    header_name: CsrfTokenHeader,
) -> Response {
    let mut response = token.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |token| {
            axum::Json(serde_json::json!({
                "token": token.token(),
                "field": field.0,
                "header": header_name.0,
            }))
            .into_response()
        },
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt as _;

    use super::{CSRF_PATH, csrf_token_handler};
    use crate::security::{CsrfLayer, config::CsrfConfig};

    fn app(csrf: Option<CsrfConfig>) -> axum::Router {
        let router = axum::Router::new().route(CSRF_PATH, axum::routing::get(csrf_token_handler));
        match csrf {
            Some(config) => router.layer(CsrfLayer::from_config(&config)),
            None => router,
        }
    }

    async fn json(response: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json")
    }

    #[tokio::test]
    async fn a_new_visitor_gets_the_token_its_new_cookie_holds() {
        let config = CsrfConfig {
            enabled: true,
            ..CsrfConfig::default()
        };
        let response = app(Some(config))
            .oneshot(
                Request::get(CSRF_PATH)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .expect("ascii")
            .to_owned();
        let body = json(response).await;
        let token = body["token"].as_str().expect("token");
        assert!(!token.is_empty());
        assert!(
            cookie.starts_with(&format!("autumn-csrf={token};")),
            "{cookie}"
        );
        assert_eq!(body["field"], "_csrf");
        assert_eq!(body["header"], "x-csrf-token");
    }

    #[tokio::test]
    async fn a_returning_visitor_gets_its_cookie_token_and_the_configured_names() {
        let config = CsrfConfig {
            enabled: true,
            form_field: "authenticity".to_owned(),
            token_header: "X-Token".to_owned(),
            ..CsrfConfig::default()
        };
        let response = app(Some(config))
            .oneshot(
                Request::get(CSRF_PATH)
                    .header(header::COOKIE, "autumn-csrf=abc-123")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        let body = json(response).await;
        assert_eq!(body["token"], "abc-123");
        assert_eq!(body["field"], "authenticity");
        assert_eq!(body["header"], "x-token");
    }

    #[tokio::test]
    async fn with_no_csrf_layer_the_route_is_a_404_that_is_not_stored() {
        let response = app(None)
            .oneshot(
                Request::get(CSRF_PATH)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}
