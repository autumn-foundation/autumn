//! A CAPTCHA that one changed `Content-Type` byte turns off.
//!
//! **Attacker:** a script with no account.
//! **Defender:** an app with `[bot_protection]` on and a public form whose
//! handler takes `Form<T>`, as the bot protection guide shows. The guide
//! promises that a form request that fails the challenge never reaches the
//! handler.
//! **Flag:** a sign-up that the handler runs with no CAPTCHA token.
//!
//! axum's `Form` reads any body whose `Content-Type` *starts with*
//! `application/x-www-form-urlencoded`. The guard challenged only that exact
//! media type. `application/x-www-form-urlencoded-x` lies between the two:
//! not a form for the guard, a form for the handler. A guard must cover every
//! request that the extractor behind it accepts.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use autumn_web::config::AutumnConfig;
use autumn_web::prelude::*;
use autumn_web::security::captcha::{BotProtectionLayer, TestCaptchaProvider};
use autumn_web::test::{TestApp, TestClient};

/// Content types that axum's `Form` reads as a form.
const READ_AS_A_FORM: [&str; 6] = [
    "application/x-www-form-urlencoded",
    "application/x-www-form-urlencoded; charset=UTF-8",
    "application/x-www-form-urlencoded-x",
    "application/x-www-form-urlencodedx; charset=UTF-8",
    "application/x-www-form-urlencoded, text/plain",
    "application/x-www-form-urlencoded/json",
];

static SIGN_UPS: AtomicUsize = AtomicUsize::new(0);

#[derive(serde::Deserialize)]
struct SignUp {
    email: String,
}

#[get("/signup")]
async fn sign_up_page(csrf: CsrfToken) -> String {
    csrf.token().to_owned()
}

#[post("/signup")]
async fn sign_up(Form(form): Form<SignUp>) -> String {
    SIGN_UPS.fetch_add(1, Ordering::SeqCst);
    format!("welcome {}", form.email)
}

#[post("/signup-axum")]
async fn sign_up_axum(
    autumn_web::reexports::axum::Form(form): autumn_web::reexports::axum::Form<SignUp>,
) -> String {
    format!("welcome {}", form.email)
}

/// The app of the guide: bot protection and CSRF from the configuration.
fn protected_app() -> TestClient {
    let mut config = AutumnConfig::default();
    config.bot_protection.enabled = true;
    config.bot_protection.secret_key = Some("captcha-secret".to_owned());
    config.security.csrf.enabled = true;
    TestApp::new()
        .config(config)
        .routes(routes![sign_up_page, sign_up])
        .build()
}

#[tokio::test]
async fn a_changed_content_type_does_not_skip_the_captcha() {
    let client = protected_app();
    // The script loads the page, as a browser does, and gets past CSRF.
    let page = client.get("/signup").send().await;
    let token = page.text();
    let cookie = page
        .headers
        .iter()
        .filter(|(name, _)| name == "set-cookie")
        .filter_map(|(_, value)| value.split(';').next())
        .collect::<Vec<_>>()
        .join("; ");

    let mut skipped = Vec::new();
    for content_type in READ_AS_A_FORM {
        let answer = client
            .post("/signup")
            .header("Cookie", &cookie)
            .header("X-CSRF-Token", &token)
            .header("Content-Type", content_type)
            .body("email=bot%40example.com")
            .send()
            .await;
        if answer.status != 400 {
            skipped.push((content_type, answer.status.as_u16(), answer.text()));
        }
    }

    assert!(
        skipped.is_empty(),
        "the handler ran with no CAPTCHA token: {skipped:#?}"
    );
    assert_eq!(SIGN_UPS.load(Ordering::SeqCst), 0, "no sign-up ran");
}

/// A client that sends such a type and a good token still gets through, with
/// its body whole.
#[tokio::test]
async fn a_good_token_passes_for_every_form_content_type() {
    let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("solved")));
    let client = TestApp::new()
        .layer(layer)
        .routes(routes![sign_up_axum])
        .build();

    for content_type in READ_AS_A_FORM {
        client
            .post("/signup-axum")
            .header("Content-Type", content_type)
            .body("cf-turnstile-response=solved&email=a%40example.com")
            .send()
            .await
            .assert_status(200)
            .assert_body_contains("welcome a@example.com");
        client
            .post("/signup-axum")
            .header("Content-Type", content_type)
            .body("cf-turnstile-response=wrong&email=a%40example.com")
            .send()
            .await
            .assert_status(400);
    }
}
