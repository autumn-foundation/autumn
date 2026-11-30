//! Theme preference and density words for framework UI (issue #3396).
//!
//! The design tokens follow the OS color scheme. A user can override it.
//! The layout reads [`Theme`] from the `autumn.theme` cookie. It renders
//! `data-theme` on `<html>`. Thus the first paint shows the correct theme.
//!
//! [`crate::widgets::theme_toggle`] posts to [`THEME_PATH`]. Mount the
//! handler with [`router`]. `autumn-widgets.js` applies the theme in place and
//! writes the same cookie. With JS, the browser sends no request.
//!
//! # Example
//!
//! ```rust
//! use autumn_web::ui::theme::{Density, Theme};
//!
//! // In a layout: `html data-theme=[theme.data_theme()] data-density=(density.as_str())`.
//! let theme = Theme::parse("dark").unwrap_or_default();
//! assert_eq!(theme.data_theme(), Some("dark"));
//! assert_eq!(Theme::System.data_theme(), None);
//! assert_eq!(Density::Compact.as_str(), "compact");
//! ```
//!
//! A shared page cache must vary on `Cookie` when the layout reads the theme.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

pub use autumn_ui::theme::{
    Density, THEME_COOKIE, THEME_COOKIE_MAX_AGE_SECS, THEME_PATH, Theme, UnknownTheme,
};

/// Longest `return_to` path the route accepts. A longer path goes to `/`.
const MAX_RETURN_TO_LEN: usize = 2048;

/// Form body of a theme change.
#[derive(Debug, serde::Deserialize)]
struct ThemeForm {
    theme: Option<String>,
    return_to: Option<String>,
}

/// A router with `POST` [`THEME_PATH`]. Merge it into the app:
///
/// ```rust,no_run
/// # async fn run() {
/// autumn_web::app()
///     .merge(autumn_web::ui::theme::router())
///     .run()
///     .await;
/// # }
/// ```
///
/// The handler stores the cookie and redirects (`303`) to the form's
/// `return_to` field, else to the `Referer` path, else to `/`. An off-site
/// or very long target goes to `/`. A missing or unknown `theme` field gives
/// `400`. The route is a normal `POST`, so the CSRF layer applies: give the
/// widget the token with [`crate::widgets::ThemeToggleConfig::csrf`].
pub fn router<S>() -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    axum::Router::new().route(THEME_PATH, axum::routing::post(set_theme))
}

async fn set_theme(headers: HeaderMap, axum::Form(form): axum::Form<ThemeForm>) -> Response {
    let Some(theme) = form.theme.as_deref().and_then(Theme::parse) else {
        return (StatusCode::BAD_REQUEST, "unknown theme").into_response();
    };
    let target = form.return_to.as_deref().map_or_else(
        || {
            crate::consent::redirect_target_from_referer(
                headers.get(header::REFERER).and_then(|v| v.to_str().ok()),
            )
        },
        |path| {
            if path.len() > MAX_RETURN_TO_LEN {
                "/".to_owned()
            } else {
                crate::consent::safe_redirect_target(path).to_owned()
            }
        },
    );
    let location =
        HeaderValue::from_str(&encode_non_ascii(&target)).unwrap_or(HeaderValue::from_static("/"));
    let mut response = StatusCode::SEE_OTHER.into_response();
    let out = response.headers_mut();
    out.insert(header::LOCATION, location);
    // Built from fixed words only, so the value is always valid.
    if let Ok(cookie) = HeaderValue::from_str(&theme.set_cookie()) {
        out.insert(header::SET_COOKIE, cookie);
    }
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Percent-encode each non-ASCII byte, so the path is plain ASCII header text.
fn encode_non_ascii(path: &str) -> String {
    use std::fmt::Write as _;
    path.bytes()
        .fold(String::with_capacity(path.len()), |mut out, byte| {
            if byte.is_ascii() {
                out.push(char::from(byte));
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
    use tower::ServiceExt as _;

    fn cookie_headers(raw: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(raw).unwrap());
        headers
    }

    #[test]
    fn from_headers_reads_the_cookie() {
        assert_eq!(Theme::from_headers(&HeaderMap::new()), Theme::System);
        assert_eq!(
            Theme::from_headers(&cookie_headers("a=1; autumn.theme=dark")),
            Theme::Dark
        );
        assert_eq!(
            Theme::from_headers(&cookie_headers("autumn.theme=purple")),
            Theme::System
        );
    }

    /// A theme is no secret, so a second cookie (for example a `Domain=`
    /// copy) must not lock the user on System. The first valid value wins.
    #[test]
    fn from_headers_takes_the_first_valid_cookie() {
        let headers = cookie_headers("autumn.theme=dark; autumn.theme=light");
        assert_eq!(Theme::from_headers(&headers), Theme::Dark);
        let headers = cookie_headers("autumn.theme=bad; autumn.theme=light");
        assert_eq!(Theme::from_headers(&headers), Theme::Light);
    }

    #[tokio::test]
    async fn extractor_reads_the_cookie() {
        let (mut parts, ()) = Request::builder()
            .header(header::COOKIE, "autumn.theme=light")
            .body(())
            .unwrap()
            .into_parts();
        let theme =
            <Theme as axum::extract::FromRequestParts<()>>::from_request_parts(&mut parts, &())
                .await
                .unwrap();
        assert_eq!(theme, Theme::Light);
    }

    async fn post(body: &str, referer: Option<&str>) -> axum::response::Response {
        let mut request = Request::post(THEME_PATH)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(referer) = referer {
            request = request.header(header::REFERER, referer);
        }
        router::<()>()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap()
    }

    fn location(response: &axum::response::Response) -> &str {
        response.headers()[header::LOCATION].to_str().unwrap()
    }

    #[tokio::test]
    async fn post_sets_the_cookie_and_returns_to_the_referer() {
        let response = post("theme=dark", Some("https://app.example/posts?page=2")).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), "/posts?page=2");
        assert_eq!(
            response.headers()[header::SET_COOKIE],
            Theme::Dark.set_cookie().as_str()
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }

    #[tokio::test]
    async fn post_prefers_return_to_over_the_referer() {
        let response = post("theme=light&return_to=%2Fsettings", Some("https://a/b")).await;
        assert_eq!(location(&response), "/settings");
    }

    #[tokio::test]
    async fn post_refuses_an_off_site_return_to() {
        for target in [
            "%2F%2Fevil.example",
            "https%3A%2F%2Fevil.example",
            "%2F%5Cevil",
            "%2F%09%2Fevil.example",
            "%2F%0D%0ASet-Cookie%3A+x%3D1",
        ] {
            let response = post(&format!("theme=dark&return_to={target}"), None).await;
            assert_eq!(location(&response), "/", "{target}");
        }
    }

    #[tokio::test]
    async fn post_percent_encodes_a_non_ascii_return_to() {
        let response = post("theme=dark&return_to=%2Fcaf%C3%A9", None).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), "/caf%C3%A9");
    }

    #[tokio::test]
    async fn post_without_a_referer_returns_home() {
        let response = post("theme=system", None).await;
        assert_eq!(location(&response), "/");
        assert_eq!(
            response.headers()[header::SET_COOKIE],
            Theme::System.set_cookie().as_str()
        );
    }

    #[tokio::test]
    async fn post_with_an_unknown_theme_is_a_bad_request() {
        for body in ["theme=blue", "", "return_to=%2F"] {
            let response = post(body, None).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
            assert!(response.headers().get(header::SET_COOKIE).is_none());
        }
    }

    #[tokio::test]
    async fn post_with_a_very_long_return_to_returns_home() {
        let long = format!("%2F{}", "a".repeat(MAX_RETURN_TO_LEN));
        let response = post(&format!("theme=dark&return_to={long}"), None).await;
        assert_eq!(location(&response), "/");
    }

    /// The route is a normal `POST`: the CSRF layer applies to it.
    #[tokio::test]
    async fn the_csrf_layer_guards_the_route() {
        let config = crate::security::CsrfConfig {
            enabled: true,
            ..Default::default()
        };
        let app = router::<()>().layer(crate::security::CsrfLayer::from_config(&config));
        let send = |body: &'static str| {
            app.clone().oneshot(
                Request::post(THEME_PATH)
                    .header(header::COOKIE, "autumn-csrf=tok123")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
            )
        };
        assert_eq!(
            send("_csrf=tok123&theme=dark").await.unwrap().status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            send("theme=dark").await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }

    /// End to end: the POST stores the cookie, and a layout that reads
    /// [`Theme`] renders `data-theme` on the next page.
    #[cfg(feature = "maud")]
    #[tokio::test]
    async fn a_layout_renders_the_stored_theme() {
        async fn page(theme: Theme) -> maud::Markup {
            maud::html! { html data-theme=[theme.data_theme()] { body { "hi" } } }
        }
        let app = router::<()>().route("/", axum::routing::get(page));
        let set = app
            .clone()
            .oneshot(
                Request::post(THEME_PATH)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from("theme=dark"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let cookie = set.headers()[header::SET_COOKIE].to_str().unwrap();
        let pair = cookie.split(';').next().unwrap().to_owned();

        let get = |cookie: Option<String>| {
            let mut request = Request::get("/");
            if let Some(cookie) = cookie {
                request = request.header(header::COOKIE, cookie);
            }
            app.clone().oneshot(request.body(Body::empty()).unwrap())
        };
        let body = |response: axum::response::Response| async move {
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        };
        let dark = body(get(Some(pair)).await.unwrap()).await;
        assert!(dark.starts_with(r#"<html data-theme="dark">"#), "{dark}");
        let system = body(get(None).await.unwrap()).await;
        assert!(system.starts_with("<html>"), "{system}");
    }
}
