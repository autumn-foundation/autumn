//! Open redirect through the step-up `return_to` after re-authentication.
//!
//! **Attacker:** anyone who can send a signed-in user a link.
//! **Defender:** an app with the generated `/reauth` flow, which checks the
//! posted `return_to` with [`step_up::validate_return_to`] and redirects to it
//! after the password is verified. The step-up guide promises this redirect
//! is "validated to be same-origin — no open redirect".
//! **Flag:** a `Location` that a browser resolves to another host.
//!
//! The attacker's link is `/reauth?return_to=/%09/evil.example/login`. The
//! form carries the value back, the user types their password into the real
//! app, and the app answers `303 Location: /<TAB>/evil.example/login`. The
//! WHATWG URL parser removes every ASCII tab and newline before it parses, so
//! the browser reads `//evil.example/login`: a scheme-relative URL on the
//! attacker's host, shown right after a password prompt. Chromium follows it.
//!
//! The other same-origin checks in the framework (`consent`,
//! `commentable`, the admin impersonation banner) refuse every ASCII control
//! byte and every backslash. `validate_return_to` must refuse the same set.

use autumn_web::prelude::*;
use autumn_web::reexports::axum::Form;
use autumn_web::reexports::axum::response::{IntoResponse, Redirect, Response};
use autumn_web::step_up;
use autumn_web::test::TestApp;

#[derive(serde::Deserialize)]
struct ReauthForm {
    #[serde(default)]
    return_to: String,
}

/// The redirect step of the generated `POST /reauth`, after the credential
/// check: the same `validate_return_to` call and the same `/account`
/// fallback.
#[post("/reauth")]
async fn reauth_submit(Form(form): Form<ReauthForm>) -> Response {
    let dest = step_up::validate_return_to(&form.return_to)
        .ok()
        .filter(|()| !form.return_to.is_empty())
        .map_or("/account", |()| form.return_to.as_str())
        .to_owned();
    Redirect::to(&dest).into_response()
}

/// What a browser does to a `Location` before it parses it: drop every ASCII
/// tab and newline (WHATWG URL "remove all ASCII tab or newline") and read a
/// backslash as a slash, as it does for http(s) URLs.
fn as_browser_reads(location: &str) -> String {
    location
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .map(|c| if c == '\\' { '/' } else { c })
        .collect()
}

/// Encoded `return_to` values that a browser would resolve off-site if the
/// server echoed them back as the `Location`.
const OFF_SITE: &[&str] = &[
    "%2F%09%2Fevil.example%2Flogin",
    "%2F%0A%2Fevil.example%2Flogin",
    "%2F%0D%2Fevil.example%2Flogin",
    "%2F%09%5Cevil.example%2Flogin",
    "%2F%5C%09evil.example%2Flogin",
    "%2F%5Cevil.example%2Flogin",
    "%2F%2Fevil.example%2Flogin",
];

#[tokio::test]
async fn reauth_never_redirects_to_another_host() {
    let client = TestApp::new().routes(routes![reauth_submit]).build();

    for encoded in OFF_SITE {
        let response = client
            .post("/reauth")
            .form(&format!("return_to={encoded}"))
            .send()
            .await;
        response.assert_status(303);
        let location = response.header("location").unwrap_or_default().to_owned();
        let read = as_browser_reads(&location);
        assert!(
            read.starts_with('/') && !read.starts_with("//"),
            "return_to={encoded} gave Location {location:?}, which a browser \
             reads as {read:?}: another host"
        );
    }
}

#[tokio::test]
async fn reauth_still_returns_to_a_same_origin_path() {
    let client = TestApp::new().routes(routes![reauth_submit]).build();

    let response = client
        .post("/reauth")
        .form("return_to=%2Faccount%2Fsettings%3Ftab%3Dsecurity")
        .send()
        .await;
    response.assert_status(303);
    response.assert_header("location", "/account/settings?tab=security");
}

#[test]
fn validate_return_to_refuses_what_a_browser_reads_as_another_host() {
    for raw in [
        "/\t/evil.example",
        "/\n/evil.example",
        "/\r/evil.example",
        "/\t\\evil.example",
        "/\\\tevil.example",
        "/a\\..\\..\\evil",
        "/x\0y",
        "/x\x7fy",
    ] {
        assert!(
            step_up::validate_return_to(raw).is_err(),
            "{raw:?} must be refused"
        );
    }
    for ok in ["/", "/account", "/a/b?c=d#e", "/search?q=a%20b"] {
        assert!(
            step_up::validate_return_to(ok).is_ok(),
            "{ok:?} is same-origin"
        );
    }
    assert_eq!(
        step_up::referer_path("https://app.example/\t/evil.example"),
        None
    );
}
