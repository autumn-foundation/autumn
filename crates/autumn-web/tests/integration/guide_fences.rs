//! Guide examples that a reader copies whole into an app.
//!
//! Each module below holds a copy of one guide fence between
//! `// guide:begin <name>` and `// guide:end <name>`, so the compiler checks
//! the code the guide shows. A text test fails when the guide's fence and the
//! copy here differ. The text tests need no feature; each compiled copy is
//! gated on the feature its guide page needs.

use super::guide_text;

const SELF: &str = include_str!("guide_fences.rs");

/// The lines between `// guide:begin <name>` and `// guide:end <name>` in
/// this file, with the module's indent removed.
fn pinned_copy(name: &str) -> String {
    let begin = format!("// guide:begin {name}");
    let end = format!("// guide:end {name}");
    let lines: Vec<&str> = SELF
        .lines()
        .skip_while(|l| l.trim() != begin)
        .skip(1)
        .take_while(|l| l.trim() != end)
        .collect();
    assert!(!lines.is_empty(), "this file has no `{begin}` block");
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| l.get(indent..).unwrap_or("").trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Fails when the first ```` ```rust ```` fence under `heading` in `guide`
/// that contains `needle` differs from the pinned copy `name`.
fn assert_fence_is_pinned(path: &str, guide: &str, heading: &str, needle: &str, name: &str) {
    let section = guide_text::section(guide, heading);
    let fence = guide_text::rust_fence_containing(&section, needle).unwrap_or_else(|| {
        panic!("{path}: `{heading}` has no ```rust fence containing `{needle}`")
    });
    let fence: Vec<&str> = fence.lines().map(str::trim_end).collect();
    assert_eq!(
        fence.join("\n"),
        pinned_copy(name),
        "{path}: the `{heading}` example differs from the copy \
         tests/integration/guide_fences.rs compiles; change both together"
    );
}

#[test]
fn bot_protection_custom_provider_is_the_compiled_one() {
    assert_fence_is_pinned(
        "docs/guide/bot-protection.md",
        include_str!("../../../../docs/guide/bot-protection.md"),
        "## Custom providers",
        "impl CaptchaProvider for MyProvider",
        "bot-protection",
    );
}

#[test]
fn i18n_localize_errors_is_the_compiled_one() {
    assert_fence_is_pinned(
        "docs/guide/i18n.md",
        include_str!("../../../../docs/guide/i18n.md"),
        "## Localizing `validator` error messages",
        "fn localize_errors(",
        "i18n-localize-errors",
    );
}

#[cfg(feature = "maud")]
mod bot_protection {
    // guide:begin bot-protection
    use std::{future::Future, pin::Pin, sync::Arc};

    use autumn_web::security::captcha::{BotProtectionLayer, CaptchaProvider};
    use autumn_web::{Markup, html};

    struct MyProvider;

    impl CaptchaProvider for MyProvider {
        fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            Box::pin(async move {
                // Call your CAPTCHA service here.
                !token.is_empty()
            })
        }

        fn form_field_name(&self) -> &'static str {
            "my-captcha-token"
        }

        fn widget_markup(&self, site_key: &str) -> Markup {
            html! {
                div data-my-captcha=(site_key) {}
                script src="https://example.com/captcha.js" {}
            }
        }
    }

    fn bot_protection() -> BotProtectionLayer {
        BotProtectionLayer::new(Arc::new(MyProvider))
    }
    // guide:end bot-protection

    use autumn_web::test::TestApp;
    use autumn_web::{post, routes};

    #[post("/submit")]
    async fn submit() -> &'static str {
        "submitted"
    }

    #[test]
    fn the_widget_names_the_site_key() {
        let markup = MyProvider.widget_markup("site-123").into_string();
        assert!(markup.contains(r#"data-my-captcha="site-123""#), "{markup}");
    }

    #[tokio::test]
    async fn the_layer_reads_the_providers_field() {
        let client = TestApp::new()
            .routes(routes![submit])
            .layer(bot_protection())
            .build();

        client
            .post("/submit")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body("my-captcha-token=abc")
            .send()
            .await
            .assert_status(200);

        client
            .post("/submit")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body("cf-turnstile-response=abc")
            .send()
            .await
            .assert_status(400);
    }
}

#[cfg(feature = "i18n")]
mod i18n_localize_errors {
    // guide:begin i18n-localize-errors
    use autumn_web::i18n::Locale;
    use validator::ValidationErrors;

    fn localize_errors(errors: &ValidationErrors, locale: &Locale) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (field, field_errors) in errors.field_errors() {
            for err in field_errors {
                let key = format!("validation.{field}.{}", err.code);
                out.push((field.to_string(), locale.t(&key)));
            }
        }
        out
    }
    // guide:end i18n-localize-errors

    use std::collections::HashMap;
    use std::sync::Arc;

    use autumn_web::i18n::{Bundle, I18nConfig};
    use validator::{Validate, ValidationError};

    #[test]
    fn a_failed_field_reads_its_message_from_the_bundle() {
        let messages = HashMap::from([(
            "en".to_owned(),
            HashMap::from([(
                "validation.email.email".to_owned(),
                "Please enter a valid email address.".to_owned(),
            )]),
        )]);
        let config = I18nConfig::default();
        let locale =
            Locale::new("en").with_bundle(Arc::new(Bundle::from_messages(messages, &config)));

        let mut errors = ValidationErrors::new();
        errors.add("email", ValidationError::new("email"));

        assert_eq!(
            localize_errors(&errors, &locale),
            vec![(
                "email".to_owned(),
                "Please enter a valid email address.".to_owned()
            )]
        );
    }

    #[derive(Validate)]
    struct SignUp {
        #[validate(email)]
        email: String,
    }

    #[test]
    fn a_derived_validator_code_is_the_key_suffix() {
        let errors = SignUp {
            email: "not-an-email".to_owned(),
        }
        .validate()
        .expect_err("not an email");
        let locale = Locale::new("en");

        // No bundle: the lookup returns the key it built.
        assert_eq!(
            localize_errors(&errors, &locale),
            vec![("email".to_owned(), "validation.email.email".to_owned())]
        );
    }
}
