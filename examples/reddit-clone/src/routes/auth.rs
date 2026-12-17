//! Authentication routes — register, login, logout.
//!
//! Demonstrates: Session extractor, password hashing (bcrypt),
//! session.insert / clear / rotate_id, flash messages, `CsrfToken`, form handling.
//!
//! Narrative walkthrough of these primitives: `docs/guide/authentication.md`.

use autumn_web::auth::{hash_password, verify_password};
use autumn_web::extract::Path;
use autumn_web::extract::State;
use autumn_web::prelude::*;
use autumn_web::reexports::axum::response::Response;
use autumn_web::storage::{Transform, VariantBudget};
use autumn_web::webhook_outbound::WebhookOutboundManager;
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use scoped_futures::ScopedFutureExt;

use crate::jobs::{UserOnboardingArgs, UserOnboardingJob};
use crate::models::{NewUser, User};
use crate::schema::users;

use super::layout::{layout, layout_with_seo};

struct AccountMailer;

#[mailer]
impl AccountMailer {
    fn welcome(&self, to: String, username: String) -> Mail {
        Mail::builder()
            .to(to)
            .subject("Welcome to Autumn Reddit")
            .html(html! {
                p { "Welcome, " strong { (username) } "!" }
                p { "Your account is ready. Go find something worth arguing about." }
            })
            .text(format!(
                "Welcome, {username}! Your account is ready. Go find something worth arguing about."
            ))
            .build()
            .expect("static welcome template should be valid")
    }
}

#[mailer_preview]
impl AccountMailer {
    fn welcome_preview() -> Mail {
        AccountMailer.welcome(
            "preview@example.com".to_owned(),
            "cool_rustacean".to_owned(),
        )
    }
}

pub fn mail_previews() -> Vec<MailPreview> {
    mail_previews![AccountMailer]
}

// ── Register ───────────────────────────────────────────────────

/// Render the "create account" form, optionally re-filling `username` /
/// `email` and showing validation `messages` inline.
///
/// Mirrors `examples/saas` and `examples/teams`'s `signup_page` (Wayfinder
/// PR #2530/#2554): every failure in [`register`] below used to
/// `Err(AutumnError::...)` straight to the framework's generic error page,
/// which threw the user off the form entirely — losing everything they'd
/// typed and giving no adjacent, actionable way to retry. `messages` renders
/// as a list rather than a single line so more than one problem can be
/// reported at once.
fn register_page(username: &str, email: &str, messages: &[String], csrf_token: &str) -> Markup {
    layout(
        "Sign Up",
        None,
        Some(csrf_token),
        html! {
            div class="max-w-md mx-auto" {
                h1 class="text-2xl font-bold mb-6" { "Create an Account" }
                @if !messages.is_empty() {
                    ul class="mb-4 text-sm text-red-600 list-disc pl-5" role="alert" {
                        @for message in messages {
                            li { (message) }
                        }
                    }
                }
                form action="/register" method="post" class="space-y-4 bg-white rounded-lg shadow p-6" {
                    input type="hidden" name="_csrf" value=(csrf_token);
                    div {
                        label for="username" class="block text-sm font-medium text-gray-700 mb-1" {
                            "Username"
                        }
                        input type="text" id="username" name="username" required
                              autocomplete="username"
                              value=(username)
                              placeholder="cool_rustacean"
                              class="w-full border border-gray-300 rounded px-3 py-2 text-sm \
                                     focus:outline-none focus:ring-2 focus:ring-orange-400";
                    }
                    div {
                        label for="email" class="block text-sm font-medium text-gray-700 mb-1" {
                            "Email"
                        }
                        input type="email" id="email" name="email" required
                              autocomplete="email"
                              value=(email)
                              placeholder="you@example.com"
                              class="w-full border border-gray-300 rounded px-3 py-2 text-sm \
                                     focus:outline-none focus:ring-2 focus:ring-orange-400";
                    }
                    div {
                        label for="password" class="block text-sm font-medium text-gray-700 mb-1" {
                            "Password"
                        }
                        input type="password" id="password" name="password" required
                              autocomplete="new-password"
                              minlength="6"
                              class="w-full border border-gray-300 rounded px-3 py-2 text-sm \
                                     focus:outline-none focus:ring-2 focus:ring-orange-400";
                    }
                    button type="submit"
                           class="w-full bg-orange-500 text-white py-2 rounded font-medium \
                                  hover:bg-orange-600 transition-colors" {
                        "Sign Up"
                    }
                    p class="text-center text-sm text-gray-500" {
                        "Already have an account? "
                        a href="/login" class="text-orange-600 hover:underline" { "Log in" }
                    }
                }
            }
        },
    )
}

#[public]
#[get("/register")]
pub async fn register_form(csrf: CsrfToken) -> Markup {
    register_page("", "", &[], csrf.token())
}

#[derive(serde::Deserialize)]
pub struct RegisterForm {
    pub username: String,
    pub email: String,
    pub password: String,
}

#[allow(clippy::too_many_arguments)]
#[public]
#[post("/register")]
pub async fn register(
    State(state): State<AppState>,
    mut db: Db,
    mailer: Mailer,
    session: Session,
    events: autumn_web::events::Events,
    flash: Flash,
    csrf: CsrfToken,
    form: Form<RegisterForm>,
) -> AutumnResult<Response> {
    let username = form.0.username.trim().to_lowercase();
    let email = form.0.email.trim().to_owned();
    let password = form.0.password;

    // Bounded copies for echoing back into the form on a rejected
    // submission only. Validation, the DB lookup/insert, and the mailer
    // below all use the full `username`/`email` above — truncating those
    // (rather than just the echo) made the too-long checks below
    // unreachable and would have created accounts under a different,
    // silently-shortened username (Codex finding on this PR). The cap
    // here exists only so an attacker can't turn a bounded error page
    // into an up-to-32MiB response (the default request-body limit) by
    // submitting an enormous value — the same amplification guard
    // `examples/saas` and `examples/teams` apply to their own signup
    // forms.
    let echo_username: String = username.chars().take(32).collect();
    let echo_email: String = email.chars().take(254).collect();

    let open = crate::config_svc()
        .get("registration_open")
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !open {
        return Ok(register_page(
            &echo_username,
            &echo_email,
            &["Registrations are currently closed".to_owned()],
            csrf.token(),
        )
        .into_response());
    }

    if username.len() < 2 || username.len() > 32 {
        return Ok(register_page(
            &echo_username,
            &echo_email,
            &["Username must be 2-32 characters".to_owned()],
            csrf.token(),
        )
        .into_response());
    }
    if !username
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Ok(register_page(
            &echo_username,
            &echo_email,
            &["Username may only contain letters, numbers, and underscores".to_owned()],
            csrf.token(),
        )
        .into_response());
    }
    if password.len() < 6 {
        return Ok(register_page(
            &echo_username,
            &echo_email,
            &["Password must be at least 6 characters".to_owned()],
            csrf.token(),
        )
        .into_response());
    }
    if !email.contains('@') {
        return Ok(register_page(
            &echo_username,
            &echo_email,
            &["Email address is invalid".to_owned()],
            csrf.token(),
        )
        .into_response());
    }

    // Check if username already taken
    let existing: i64 = users::table
        .filter(users::username.eq(&username))
        .count()
        .get_result(&mut *db)
        .await?;

    if existing > 0 {
        return Ok(register_page(
            &echo_username,
            &echo_email,
            &["Username already taken".to_owned()],
            csrf.token(),
        )
        .into_response());
    }

    let hashed = hash_password(&password).await?;
    let new_user = NewUser {
        username: username.clone(),
        password_hash: hashed,
    };

    let email_for_tx = email.clone();
    let tx_result = db
        .tx(move |conn| {
            async move {
                // A duplicate username hits the `users_username_key` UNIQUE
                // constraint (Postgres's default name for an unnamed
                // `UNIQUE` column — see `up.sql`'s `username TEXT NOT NULL
                // UNIQUE` — the same convention `examples/saas` and
                // `examples/teams` document for their own `users` table);
                // classified here rather than folded into the blanket `?`
                // below so the handler can redisplay the form inline
                // instead of navigating to a generic error page (Wayfinder:
                // error-path inventory) — see the match on `tx_result`
                // below. Any other error, including a `UniqueViolation` on a
                // different constraint, still propagates as the real
                // 500/503 it is.
                let insert_err_to_conflict = |err: AutumnError| {
                    if autumn_web::error::unique_violation_field(
                        &err,
                        &[("users_username_key", "username", "Username already taken")],
                    )
                    .is_some()
                    {
                        AutumnError::conflict_msg("Username already taken")
                    } else {
                        err
                    }
                };
                let user: User = match diesel::insert_into(users::table)
                    .values(&new_user)
                    .returning(User::as_returning())
                    .get_result(conn)
                    .await
                {
                    Ok(user) => user,
                    Err(err) => return Err(insert_err_to_conflict(err.into())),
                };

                // The default profile uses the Postgres job backend, so the
                // job row is inserted on this transaction connection.
                autumn_web::job::enqueue_on_conn(
                    UserOnboardingJob::NAME,
                    UserOnboardingArgs::from_user(&user),
                    conn,
                )
                .await?;

                AccountMailer.deliver_later_welcome(&mailer, email_for_tx, user.username.clone());

                Ok::<_, AutumnError>(user)
            }
            .scope_boxed()
        })
        .await;
    let user = match tx_result {
        Ok(user) => user,
        // Redisplay the form inline for the one classified, user-fixable
        // failure (duplicate username, e.g. a race against the
        // availability check above); anything else propagates as a real
        // server error, unchanged from before.
        Err(err) if err.status() == StatusCode::CONFLICT => {
            return Ok(register_page(
                &echo_username,
                &echo_email,
                &["Username already taken".to_owned()],
                csrf.token(),
            )
            .into_response());
        }
        Err(err) => return Err(err),
    };

    // Publish a typed domain event. Listeners (see `crate::listeners`) react
    // independently — adding a new reaction needs zero edits to this handler.
    // Use the injected `Events` extractor so dispatch is scoped to this app.
    events
        .publish(crate::events::UserSignedUp {
            user_id: user.id,
            username: user.username.clone(),
        })
        .await?;

    // Dispatch the outbound webhook event on "user.created"
    if let Some(manager) = state.extension::<WebhookOutboundManager>() {
        let dispatch_result = manager.dispatch(&state, "user.created", &user).await;
        if let Err(e) = dispatch_result {
            tracing::error!(error = %e, "Failed to dispatch user.created webhook event");
        }
    }

    // Log in immediately after registration
    session.rotate_id().await;
    session.insert("user_id", user.id.to_string()).await;
    session.insert("username", &user.username).await;
    session.insert("role", &user.role).await;

    flash
        .success(format!("Welcome to autumn/reddit, u/{}!", user.username))
        .await;
    Ok(Redirect::to("/").into_response())
}

// ── Login ──────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn welcome_email_is_captured_as_eml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mailer = Mailer::builder()
            .transport(Transport::File)
            .from("Autumn <noreply@example.com>")
            .file_dir(dir.path())
            .build()
            .expect("file mailer should build");

        AccountMailer
            .send_welcome(
                &mailer,
                "new-user@example.com".to_owned(),
                "cool_rustacean".to_owned(),
            )
            .await
            .expect("send should succeed");

        let entry = std::fs::read_dir(dir.path())
            .expect("mail dir exists")
            .next()
            .expect("one email should be captured")
            .expect("dir entry");
        let eml = std::fs::read_to_string(entry.path()).expect("eml readable");
        assert!(eml.contains("To:"), "missing To header: {eml}");
        assert!(
            eml.contains("new-user@example.com"),
            "missing recipient address: {eml}"
        );
        assert!(eml.contains("Subject: Welcome to Autumn Reddit"));
        assert!(eml.contains("cool_rustacean"));
    }

    #[tokio::test]
    async fn onboarding_enqueue_failure_is_returned_to_registration() {
        let user = User {
            id: 42,
            username: "ferris".to_owned(),
            password_hash: "hashed".to_owned().into(),
            karma: 0,
            role: "user".to_owned(),
            created_at: autumn_web::time::civil::DateTime::constant(1970, 1, 1, 0, 0, 0, 0),
            avatar: None,
        };

        let error = UserOnboardingJob::enqueue(UserOnboardingArgs::from_user(&user))
            .await
            .expect_err("missing job runtime should fail registration");

        assert!(
            error.to_string().contains("job runtime is not initialized"),
            "unexpected error: {error}"
        );
    }

    // ── Error-path inventory (Wayfinder) ────────────────────────────
    //
    // Baseline before this fix: `register` and `login` returned
    // `Err(AutumnError::...)` on every failure mode below, which the
    // framework renders as a full-page navigation away from the form —
    // losing the username/email the user had typed and giving no
    // adjacent, actionable way to retry. These tests pin the fix: the
    // pure render functions the handlers now call on failure preserve
    // the submitted values and surface the message inline.

    #[test]
    fn register_page_preserves_username_and_email_on_failure() {
        let html = register_page(
            "cool_rustacean",
            "cool@example.com",
            &["Username already taken".to_owned()],
            "csrf-tok-xyz",
        )
        .into_string();
        assert!(html.contains(r#"value="cool_rustacean""#), "{html}");
        assert!(html.contains(r#"value="cool@example.com""#), "{html}");
        assert!(html.contains("Username already taken"), "{html}");
        assert!(html.contains(r#"role="alert""#), "{html}");
    }

    #[test]
    fn register_page_lists_multiple_messages() {
        let html = register_page(
            "",
            "",
            &[
                "Username must be 2-32 characters".to_owned(),
                "Password must be at least 6 characters".to_owned(),
            ],
            "csrf-tok-xyz",
        )
        .into_string();
        assert!(html.contains("Username must be 2-32 characters"), "{html}");
        assert!(
            html.contains("Password must be at least 6 characters"),
            "{html}"
        );
    }

    #[test]
    fn register_page_clean_when_no_messages() {
        let html = register_page("", "", &[], "csrf-tok-xyz").into_string();
        assert!(!html.contains(r#"role="alert""#), "{html}");
    }

    #[test]
    fn login_page_preserves_username_on_failure() {
        let html = login_page(
            "cool_rustacean",
            "csrf-tok-xyz",
            Some("Invalid username or password"),
        )
        .into_string();
        assert!(html.contains(r#"value="cool_rustacean""#), "{html}");
        assert!(html.contains("Invalid username or password"), "{html}");
        assert!(html.contains(r#"role="alert""#), "{html}");
    }

    #[test]
    fn login_page_clean_when_no_error() {
        let html = login_page("", "csrf-tok-xyz", None).into_string();
        assert!(!html.contains(r#"role="alert""#), "{html}");
    }
}

/// Render the login form, optionally re-filling `username` and showing an
/// authentication `error` inline.
///
/// Mirrors `register_page` (Wayfinder PR #2530/#2554 pattern): a failed
/// login used to `Err(AutumnError::...)` straight to the framework's
/// generic error page, throwing the user off the form entirely and losing
/// the username they'd typed.
fn login_page(username: &str, csrf_token: &str, error: Option<&str>) -> Markup {
    layout(
        "Log In",
        None,
        Some(csrf_token),
        html! {
            div class="max-w-md mx-auto" {
                h1 class="text-2xl font-bold mb-6" { "Log In" }
                @if let Some(error) = error {
                    p class="mb-4 text-sm text-red-600" role="alert" { (error) }
                }
                form action="/login" method="post" class="space-y-4 bg-white rounded-lg shadow p-6" {
                    input type="hidden" name="_csrf" value=(csrf_token);
                    div {
                        label for="username" class="block text-sm font-medium text-gray-700 mb-1" {
                            "Username"
                        }
                        input type="text" id="username" name="username" required
                              autocomplete="username"
                              value=(username)
                              class="w-full border border-gray-300 rounded px-3 py-2 text-sm \
                                     focus:outline-none focus:ring-2 focus:ring-orange-400";
                    }
                    div {
                        label for="password" class="block text-sm font-medium text-gray-700 mb-1" {
                            "Password"
                        }
                        input type="password" id="password" name="password" required
                              autocomplete="current-password"
                              class="w-full border border-gray-300 rounded px-3 py-2 text-sm \
                                     focus:outline-none focus:ring-2 focus:ring-orange-400";
                    }
                    button type="submit"
                           class="w-full bg-orange-500 text-white py-2 rounded font-medium \
                                  hover:bg-orange-600 transition-colors" {
                        "Log In"
                    }
                    p class="text-center text-sm text-gray-500" {
                        "New here? "
                        a href="/register" class="text-orange-600 hover:underline" { "Create an account" }
                    }
                }
            }
        },
    )
}

#[public]
#[get("/login")]
pub async fn login_form(csrf: CsrfToken) -> Markup {
    login_page("", csrf.token(), None)
}

#[derive(serde::Deserialize)]
pub struct LoginForm {
    pub username: String,
    pub password: String,
}

#[public]
#[post("/login")]
pub async fn login(
    mut db: Db,
    session: Session,
    flash: Flash,
    csrf: CsrfToken,
    form: Form<LoginForm>,
) -> AutumnResult<Response> {
    let username = form.0.username.trim().to_lowercase();

    // Bounded copy for echoing back on a rejected submission only (same
    // amplification guard as `register`, above): the DB lookup below must
    // use the full `username`, or an overlong submission whose first 32
    // characters happen to match a real, shorter account would silently
    // authenticate against that account instead of failing to match
    // (Codex finding on this PR) — no stored username can be longer than
    // 32 characters (`register` enforces that on the way in), so the full
    // `username` either matches a real row or matches nothing.
    let echo_username: String = username.chars().take(32).collect();

    let user: Option<User> = users::table
        .filter(users::username.eq(&username))
        .select(User::as_select())
        .first(&mut *db)
        .await
        .optional()?;

    let Some(user) = user else {
        return Ok(login_page(
            &echo_username,
            csrf.token(),
            Some("Invalid username or password"),
        )
        .into_response());
    };

    if !verify_password(&form.0.password, &user.password_hash).await? {
        return Ok(login_page(
            &echo_username,
            csrf.token(),
            Some("Invalid username or password"),
        )
        .into_response());
    }

    // Rotate session ID to prevent session fixation
    session.rotate_id().await;
    session.insert("user_id", user.id.to_string()).await;
    session.insert("username", &user.username).await;
    session.insert("role", &user.role).await;

    flash
        .success(format!("Welcome back, u/{}!", user.username))
        .await;
    Ok(Redirect::to("/").into_response())
}

// ── Logout ─────────────────────────────────────────────────────

#[public]
#[post("/logout")]
pub async fn logout(
    session: Session,
    flash: Flash,
) -> autumn_web::reexports::axum::response::Response {
    // Clear the session data and rotate the id so the old cookie can't be
    // replayed, while letting a one-shot "signed out" notice ride the rotated
    // session through to the front page.
    session.clear().await;
    session.rotate_id().await;
    flash.info("You have been signed out.").await;
    super::layout::hx_redirect_to("/")
}

// ── Profile ────────────────────────────────────────────────────

/// A user's public profile.
///
/// This is the route where `robots = "noindex"` actually does its job, and it
/// is worth understanding why. The directive only works if a crawler FETCHES
/// the page and reads the tag. Two things have to be true for that:
///
///   1. `robots.txt` must not block the URL. A `Disallow` line stops the
///      fetch, so the crawler never sees the tag -- and the URL can still be
///      indexed from an inbound link, with no content and no way to remove it.
///      `autumn.toml` deliberately does not list `/u/`.
///   2. The page must be reachable without a session. This route is public;
///      `submit_form` is `#[secured]`, so an anonymous crawler gets the login
///      redirect there rather than the tag.
///
/// Profiles are the natural thing to keep out of an index: thin, near-duplicate
/// pages whose content lives on the posts they link to.
///
/// See `docs/guide/seo.md`, "Keep a page out of the index".
#[allow(clippy::too_many_arguments)]
#[public]
#[get("/u/{username}", seo(og_type = "profile", robots = "noindex, follow"))]
pub async fn profile(
    seo: SeoMeta,
    State(state): State<AppState>,
    Path(name): Path<String>,
    session: Session,
    csrf: CsrfToken,
    mut db: Db,
) -> AutumnResult<Markup> {
    let current_user = session.get("username").await;

    let user: User = users::table
        .filter(users::username.eq(&name))
        .select(User::as_select())
        .first(&mut *db)
        .await
        .map_err(|_| AutumnError::not_found_msg(format!("User u/{name} not found")))?;

    // Serve the avatar as a lazily-generated 64×64 thumbnail with EXIF
    // stripped.  The variant is content-addressed and generated at most
    // once; subsequent requests are a single head() cache hit.  In dev
    // the URL is an HMAC-signed `/_blobs/…` link; in prod it's a real
    // S3 presigned URL.  The expiry is long because the variant key is
    // immutable — same source + same spec always produces the same bytes.
    let avatar_url = match (
        user.avatar.as_ref(),
        state.extension::<autumn_web::storage::BlobStoreState>(),
    ) {
        (Some(blob), Some(blobs)) => {
            let store = blobs.store();
            let budget = VariantBudget::default();
            blob.variant(
                "thumb",
                &[
                    Transform::resize_to_limit(64, 64),
                    Transform::strip_metadata(),
                ],
            )
            .url(&**store, &budget, std::time::Duration::from_secs(3600))
            .await
            .ok()
        }
        _ => None,
    };
    let is_self = current_user.as_deref() == Some(user.username.as_str());

    // `follow` and not `nofollow`: keep this page out of the index, but let
    // crawlers walk the links to the user's posts, which DO belong there.
    let seo = crate::seo::with_canonical(
        seo.title(format!("u/{} \u{2022} Autumn Reddit", user.username))
            .description(format!(
                "The profile of u/{} on Autumn Reddit.",
                user.username
            )),
        &__autumn_path_profile(&user.username),
    );

    Ok(layout_with_seo(
        seo,
        current_user.as_deref(),
        Some(csrf.token()),
        html! {
            div class="bg-white rounded-lg shadow p-6" {
                div class="flex items-center gap-4 mb-4" {
                    @if let Some(url) = &avatar_url {
                        img src=(url) alt=(format!("u/{} avatar", user.username))
                            class="w-16 h-16 rounded-full object-cover";
                    } @else {
                        div class="w-16 h-16 bg-orange-100 text-orange-600 rounded-full \
                                   flex items-center justify-center text-2xl font-bold" {
                            (user.username.chars().next().unwrap_or('?').to_uppercase().to_string())
                        }
                    }
                    div {
                        h1 class="text-2xl font-bold" { "u/" (user.username) }
                        p class="text-sm text-gray-500" {
                            (user.karma) " karma"
                            " \u{2022} joined "
                            (user.created_at.strftime("%b %d, %Y"))
                        }
                        @if is_self {
                            p class="text-xs mt-1" {
                                a href="/settings/avatar"
                                  class="text-orange-600 hover:underline" { "Change picture" }
                            }
                        }
                    }
                }
            }
        },
    ))
}

autumn_web::paths![register_form, register, login_form, login, logout, profile];
