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

#[test]
fn page_cache_layer_is_the_compiled_one() {
    assert_fence_is_pinned(
        "docs/guide/fragment-caching.md",
        include_str!("../../../../docs/guide/fragment-caching.md"),
        "## Response caching: cache a whole page",
        "fn product_pages()",
        "page-cache",
    );
}

#[cfg(feature = "cache-moka")]
mod page_cache {
    // guide:begin page-cache
    use std::time::Duration;

    use autumn_web::cache::{CacheResponseLayer, MokaCache};

    fn product_pages() -> CacheResponseLayer {
        // At most 1,000 pages, each for five minutes.
        CacheResponseLayer::from_cache(MokaCache::new(1_000, Some(Duration::from_secs(300))))
    }
    // guide:end page-cache

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use autumn_web::cache::Cache;
    use autumn_web::extract::{Path, State};
    use autumn_web::test::{TestApp, TestClient};
    use autumn_web::{AppState, get, routes};

    /// Handler runs, counted per app so tests do not share it.
    #[derive(Default)]
    struct Runs(AtomicUsize);

    fn next_run(state: &AppState) -> usize {
        let runs = state.extension::<Runs>().expect("the test installs Runs");
        runs.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    #[get("/{id}")]
    async fn product(State(state): State<AppState>, Path(id): Path<i64>) -> String {
        format!("product {id} run {}", next_run(&state))
    }

    async fn body(client: &TestClient, path: &str) -> String {
        client.get(path).send().await.assert_ok().text()
    }

    #[tokio::test]
    async fn scoped_answers_a_repeat_request_from_the_cache() {
        let client = TestApp::new()
            .scoped("/products", product_pages(), routes![product])
            .build();
        client.state().insert_extension(Runs::default());

        assert_eq!(body(&client, "/products/1").await, "product 1 run 1");
        assert_eq!(body(&client, "/products/1").await, "product 1 run 1");
        assert_eq!(body(&client, "/products/2").await, "product 2 run 2");
        assert_eq!(body(&client, "/products/1?a=b").await, "product 1 run 3");
    }

    #[get("/{id}")]
    async fn post(State(state): State<AppState>, Path(id): Path<i64>) -> String {
        format!("post {id} run {}", next_run(&state))
    }

    /// Two groups on one store keep their own pages (#4255).
    #[tokio::test]
    async fn scoped_groups_can_share_one_store() {
        let store: Arc<dyn Cache> = Arc::new(MokaCache::new(100, None));
        let client = TestApp::new()
            .scoped(
                "/products",
                CacheResponseLayer::from_shared(store.clone()),
                routes![product],
            )
            .scoped(
                "/posts",
                CacheResponseLayer::from_shared(store.clone()),
                routes![post],
            )
            .build();
        client.state().insert_extension(Runs::default());

        assert_eq!(body(&client, "/products/1").await, "product 1 run 1");
        assert_eq!(body(&client, "/posts/1").await, "post 1 run 2");
        assert_eq!(body(&client, "/products/1").await, "product 1 run 1");

        store.invalidate("http:/posts/1");
        assert_eq!(body(&client, "/posts/1").await, "post 1 run 3");
        assert_eq!(body(&client, "/products/1").await, "product 1 run 1");
    }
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
