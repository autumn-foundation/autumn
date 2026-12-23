//! Authentication utilities for Autumn applications.
//!
//! Provides password hashing, an [`Auth<T>`] extractor for retrieving the
//! authenticated user, and a [`RequireAuth`] middleware layer for protecting
//! routes.
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use autumn_web::prelude::*;
//! use autumn_web::auth::{Auth, PasswordDigest, hash_password, verify_password};
//! use autumn_web::session::Session;
//!
//! #[derive(Clone)]
//! struct User { id: i64, name: String }
//!
//! #[post("/register")]
//! async fn register() -> AutumnResult<&'static str> {
//!     let digest = hash_password("secret123").await?;
//!     // Save the digest to the database...
//!     Ok("registered")
//! }
//!
//! #[post("/login")]
//! async fn login(session: Session) -> AutumnResult<&'static str> {
//!     // Verify credentials...
//!     let stored = PasswordDigest::new("$2b$12$..."); // from database
//!     if verify_password("secret123", &stored).await? {
//!         session.insert("user_id", "42").await;
//!         Ok("logged in")
//!     } else {
//!         Err(AutumnError::bad_request_msg("invalid credentials"))
//!     }
//! }
//! ```
//!
//! ## Password hashing
//!
//! Uses bcrypt with a default cost of 12. The [`hash_password`] and
//! [`verify_password`] functions are simple wrappers that return
//! [`AutumnResult`](crate::AutumnResult). Both use [`PasswordDigest`], which
//! has no `Serialize` impl and a redacted `Debug`. See [`secret`].
//!
//! ## The `Auth<T>` extractor
//!
//! [`Auth<T>`] extracts the authenticated user from request extensions.
//! It is typically populated by a custom middleware which might call
//! `request.extensions_mut().insert(user)` in a handler. Returns `401 Unauthorized` if no
//! user is present.
//!
//! ## Route protection with `RequireAuth`
//!
//! The [`RequireAuth`] layer rejects unauthenticated requests with
//! `401 Unauthorized` before they reach the handler. It checks for the
//! presence of a session key (default: `"user_id"`).

#[cfg(feature = "oauth2")]
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
#[cfg(feature = "oauth2")]
use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use http::request::Parts;
#[cfg(feature = "oauth2")]
use jsonwebtoken::jwk::JwkSet;
#[cfg(feature = "oauth2")]
use serde::Deserialize;
#[cfg(feature = "oauth2")]
use url::Url;

pub mod password;
pub use password::{
    BreachCheck, PasswordConfig, PasswordFailure, PasswordPolicy, PasswordValidation,
    validate_password,
};

pub mod impersonation;
pub use impersonation::{
    BEGIN_AUDIT_ACTION, END_AUDIT_ACTION, IMPERSONATED_SESSION_KEY, IMPERSONATION_SESSION_ID_KEY,
    IMPERSONATOR_IDENTITY_SESSION_KEY, IMPERSONATOR_ROLE_SESSION_KEY, IMPERSONATOR_SESSION_KEY,
    IMPERSONATOR_STEP_UP_SESSION_KEY, Impersonation, ImpersonationGate, ImpersonationPolicy,
    ImpersonationState, ImpersonationTarget, RESERVED_SESSION_KEYS, audit_actor_id,
    begin_impersonation, end_impersonation, impersonation_state, impersonator_id, is_impersonating,
    is_reserved_session_key,
};

pub mod remember;
pub mod secret;
pub use remember::{
    DEFAULT_ROTATION_GRACE_SECS, RememberConfig, RememberCredential, RememberDecision,
    RememberRecord, build_remember_clear_cookie, build_remember_cookie, constant_time_eq,
    default_rotation_grace, evaluate_remember, format_remember_cookie_value,
    generate_remember_credential, generate_token, hash_remember_token, parse_remember_cookie_value,
    verify_remember_token,
};
pub use secret::{PasswordDigest, TokenDigest};

pub mod principal_id;
pub mod user_id;
pub use principal_id::PrincipalId;
pub use user_id::UserId;

// ── Password hashing ────────────────────────────────────────────

/// Default bcrypt cost factor.
const DEFAULT_BCRYPT_COST: u32 = 12;

/// Hash a plaintext password using bcrypt.
///
/// Returns a [`PasswordDigest`] to store in the database. The digest has no
/// `Serialize` impl and its `Debug` is redacted.
///
/// # Errors
///
/// Returns an error if bcrypt hashing fails (extremely unlikely).
///
/// # Examples
///
/// ```rust
/// use autumn_web::auth::hash_password;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let digest = hash_password("my_secret").await.unwrap();
/// assert!(digest.expose_secret().starts_with("$2b$"));
/// # });
/// ```
pub async fn hash_password(password: &str) -> crate::AutumnResult<PasswordDigest> {
    let password = password.to_string();
    crate::time::spawn_blocking(move || {
        bcrypt::hash(password, DEFAULT_BCRYPT_COST)
            .map(PasswordDigest::from)
            .map_err(|e| crate::AutumnError::from(std::io::Error::other(e.to_string())))
    })
    .await
    .map_err(|e| crate::AutumnError::from(std::io::Error::other(e.to_string())))?
}

/// Verify a plaintext password against a bcrypt [`PasswordDigest`].
///
/// Returns `true` if the password matches the digest. A malformed digest
/// returns `false` and takes the same time as a real check.
///
/// # Errors
///
/// Returns an error if bcrypt verification fails.
///
/// # Examples
///
/// ```rust
/// use autumn_web::auth::{hash_password, verify_password};
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let digest = hash_password("my_secret").await.unwrap();
/// assert!(verify_password("my_secret", &digest).await.unwrap());
/// assert!(!verify_password("wrong_password", &digest).await.unwrap());
/// # });
/// ```
pub async fn verify_password(password: &str, digest: &PasswordDigest) -> crate::AutumnResult<bool> {
    let password = password.to_string();
    let hash = digest.expose_secret();

    // A bcrypt hash is 60 characters and starts with "$".
    let is_valid_format = hash.len() == 60 && hash.starts_with('$');

    let hash_to_verify = if is_valid_format {
        hash.to_string()
    } else {
        // Verify against a dummy hash anyway so a malformed hash takes the same time.
        "$2b$12$KIXe8K4j1sH6/xH.x9d71uJ5Jk8t6O4m6Q110g4H8y1r6J6O6O6O6".to_string()
    };

    let result = crate::time::spawn_blocking(move || bcrypt::verify(&password, &hash_to_verify))
        .await
        .map_err(|e| crate::AutumnError::from(std::io::Error::other(e.to_string())))?;

    if !is_valid_format {
        return Ok(false);
    }

    result.map_err(|e| crate::AutumnError::from(std::io::Error::other(e.to_string())))
}

// ── Runtime check for #[secured] macro ──────────────────────────

/// Runtime authentication and authorization check used by the
/// `#[secured]` proc macro. **Not intended for direct use** -- use
/// `#[secured]` instead.
///
/// Checks the session for the configured auth key (default: `"user_id"`).
/// If `roles` is non-empty, also checks that the session's `"role"` value
/// matches at least one of the given roles.
///
/// Returns `401 Unauthorized` if not authenticated, or `403 Forbidden`
/// if the user lacks the required role.
#[doc(hidden)]
pub async fn __check_secured(
    session: &crate::session::Session,
    roles: &[&str],
) -> crate::AutumnResult<()> {
    __check_secured_with_key(session, "user_id", roles).await
}

/// Runtime check used by `#[secured]` when `AppState` is available.
///
/// Accepts the configured auth session key so generated login/signup/reset
/// handlers and `#[secured]` resolve authentication through the same session
/// entry.
#[doc(hidden)]
pub async fn __check_secured_with_key(
    session: &crate::session::Session,
    auth_session_key: &str,
    roles: &[&str],
) -> crate::AutumnResult<()> {
    let Some(user_id) = UserId::from_session(session, auth_session_key).await else {
        return Err(crate::AutumnError::unauthorized_msg(
            "authentication required",
        ));
    };

    // Publish the actor for audit attribution (#1383), unless an outer layer already set one:
    // this check runs inside the handler, so on a `RequireApiToken` route that also carries a
    // session cookie the token principal must win. While impersonating (#1394) the actor is the
    // operator; the log context's `user_id` (#1169) is always the effective user.
    if crate::current::Current::actor().is_none() {
        crate::current::Current::set_actor(impersonation::audit_actor_id(session, &user_id).await);
    }
    crate::log::context::set_user_id(user_id);

    if !roles.is_empty() {
        let user_role = session.get("role").await.unwrap_or_default();
        if !roles.iter().any(|&r| r == user_role) {
            return Err(crate::AutumnError::forbidden_msg(
                "insufficient permissions",
            ));
        }
    }

    Ok(())
}

/// Runtime scope check used by `#[secured(scopes = [...])]`. **Not intended for
/// direct use** — use `#[secured]` instead.
///
/// Default-deny: with a non-empty `required_scopes`, every required scope must
/// be present in the authenticating token's granted scopes, otherwise `403
/// Forbidden`. An empty requirement is a no-op (`Ok`). A token with no granted
/// scopes (`granted == None`) is denied whenever a scope is required, so a pure
/// service token that lacks the scope is rejected.
// Async with no await, so the macro can `.await` every check it emits.
#[doc(hidden)]
#[allow(clippy::unused_async)]
pub async fn __check_secured_scopes(
    granted: Option<&ApiTokenScopes>,
    required_scopes: &[&str],
) -> crate::AutumnResult<()> {
    if required_scopes.is_empty() {
        return Ok(());
    }
    let granted: &[String] = granted.map_or(&[], |g| g.0.as_slice());
    if required_scopes
        .iter()
        .all(|req| granted.iter().any(|g| g == req))
    {
        Ok(())
    } else {
        Err(crate::AutumnError::forbidden_msg("insufficient scope"))
    }
}

// ── Auth<T> extractor ───────────────────────────────────────────

/// Extractor that retrieves the authenticated user from request extensions.
///
/// Handlers can declare `Auth<MyUser>` as a parameter to access the
/// current user. If no user is present in the request extensions,
/// a `401 Unauthorized` response is returned automatically.
///
/// ## Populating the user
///
/// The user is typically inserted into request extensions by middleware.
/// For example, a custom middleware can load the user from the session
/// and call `request.extensions_mut().insert(user)`.
///
/// ## Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
/// use autumn_web::auth::Auth;
///
/// #[derive(Clone)]
/// struct CurrentUser { id: i64, name: String }
///
/// #[get("/profile")]
/// async fn profile(Auth(user): Auth<CurrentUser>) -> String {
///     format!("Hello, {}!", user.name)
/// }
/// ```
pub struct Auth<T>(pub T);

impl<T, S> FromRequestParts<S> for Auth<T>
where
    T: Clone + Send + Sync + 'static,
    S: Send + Sync,
{
    type Rejection = AuthRejection;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let user = parts.extensions.get::<T>().cloned();
        async move { user.map_or_else(|| Err(AuthRejection), |user| Ok(Self(user))) }
    }
}

/// Rejection type for [`Auth<T>`] when no authenticated user is present.
#[derive(Debug)]
pub struct AuthRejection;

impl IntoResponse for AuthRejection {
    fn into_response(self) -> Response {
        crate::AutumnError::unauthorized_msg("authentication required").into_response()
    }
}

impl std::fmt::Display for AuthRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("authentication required")
    }
}

// ── RequireAuth middleware ───────────────────────────────────────

/// Tower [`tower::Layer`] that rejects unauthenticated requests with `401`.
///
/// Checks for a specific key in the session to determine if the request
/// is authenticated. If the key is missing, the request is rejected before
/// reaching the handler.
///
/// On success, the resolved principal value is also inserted as a
/// [`crate::security::RateLimitPrincipal`] extension so that
/// `key_strategy = "authenticated_principal"` works out of the box.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::auth::RequireAuth;
/// use autumn_web::reexports::axum::{Router, routing::get};
/// use autumn_web::AppState;
///
/// // Protect all routes under /admin
/// let admin_routes = Router::<AppState>::new()
///     .route("/dashboard", get(|| async { "admin" }))
///     .layer(RequireAuth::new("user_id"));
/// ```
#[derive(Clone)]
pub struct RequireAuth {
    session_key: Arc<str>,
}

impl RequireAuth {
    /// Create a new `RequireAuth` layer that checks for the given session key.
    pub fn new(session_key: impl Into<String>) -> Self {
        Self {
            session_key: Arc::from(session_key.into()),
        }
    }
}

impl<S> tower::Layer<S> for RequireAuth {
    type Service = RequireAuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RequireAuthService {
            inner,
            session_key: Arc::clone(&self.session_key),
        }
    }
}

/// Tower [`tower::Service`] produced by [`RequireAuth`].
#[derive(Clone)]
pub struct RequireAuthService<S> {
    inner: S,
    session_key: Arc<str>,
}

impl<S, ResBody> tower::Service<axum::extract::Request> for RequireAuthService<S>
where
    S: tower::Service<axum::extract::Request, Response = Response<ResBody>>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ResBody: From<String> + Default + Send + 'static,
{
    type Response = Response<ResBody>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: axum::extract::Request) -> Self::Future {
        let session_key = Arc::clone(&self.session_key);
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);

        Box::pin(async move {
            let session = req.extensions().get::<crate::session::Session>().cloned();

            let user_id = if let Some(ref session) = session {
                UserId::from_session(session, &session_key).await
            } else {
                None
            };

            if let Some(user_id) = user_id {
                // Lets `key_strategy = "authenticated_principal"` work with no extra middleware.
                // Keyed on the operator while impersonating (#2347).
                let throttle_id = match session.as_ref() {
                    Some(session) => impersonation::audit_actor_id(session, &user_id).await,
                    None => user_id.clone(),
                };
                req.extensions_mut()
                    .insert(crate::security::RateLimitPrincipal(throttle_id.into()));
                // Same rules as `__check_secured_with_key`: the first resolver of the actor wins
                // (#1383), the actor is the operator while impersonating (#1394), and the log
                // context's `user_id` (#1169) is set unconditionally.
                if crate::current::Current::actor().is_none() {
                    let actor = match session.as_ref() {
                        Some(session) => impersonation::audit_actor_id(session, &user_id).await,
                        None => user_id.clone(),
                    };
                    crate::current::Current::set_actor(actor);
                }
                crate::log::context::set_user_id(user_id);
                inner.call(req).await
            } else {
                let body = crate::error::problem_details_json_string(
                    StatusCode::UNAUTHORIZED,
                    "authentication required",
                    None,
                    None,
                    req.extensions()
                        .get::<crate::middleware::RequestId>()
                        .map(std::string::ToString::to_string),
                    Some(req.uri().path().to_owned()),
                    true,
                );
                let response = Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .header(http::header::CONTENT_TYPE, "application/problem+json")
                    .body(ResBody::from(body))
                    .unwrap_or_default();
                Ok(response)
            }
        })
    }
}

// ── Auth configuration ──────────────────────────────────────────

/// Configuration for authentication.
///
/// # Defaults
///
/// | Field | Default |
/// |-------|---------|
/// | `bcrypt_cost` | `12` |
/// | `session_key` | `"user_id"` |
#[derive(Debug, Clone, serde::Deserialize)]
pub struct AuthConfig {
    /// Bcrypt cost factor for password hashing.
    #[serde(default = "default_bcrypt_cost")]
    pub bcrypt_cost: u32,

    /// Session key used to identify authenticated users.
    #[serde(default = "default_session_key")]
    pub session_key: String,

    /// OAuth2/OIDC provider configuration by provider key
    /// (for example: `github`, `google`, `okta`).
    #[cfg(feature = "oauth2")]
    #[serde(default)]
    pub oauth2: OAuth2Config,

    /// Account-linking policy for unknown OAuth2/OIDC identities.
    ///
    /// - `create_account` (default): a new local account is created on first sign-in.
    /// - `require_local_signup_first`: returns an error unless the user already has
    ///   a local account linked to their provider identity.
    #[cfg(feature = "oauth2")]
    #[serde(default)]
    pub oauth_linking_policy: OAuthLinkingPolicy,

    /// `WebAuthn` / passkey configuration.
    ///
    /// Required when using `autumn generate auth --passkeys`. Set in `autumn.toml`:
    ///
    /// ```toml
    /// [auth.webauthn]
    /// rp_id = "example.com"
    /// rp_name = "My App"
    /// rp_origin = "https://example.com"
    /// ```
    #[cfg(feature = "webauthn")]
    #[serde(default)]
    pub webauthn: WebAuthnConfig,

    /// Account lockout policy for the generated login endpoint.
    ///
    /// Protects individual accounts from credential-stuffing attacks by locking
    /// them after a burst of failed login attempts, even when those attempts
    /// arrive from rotating source IPs.
    ///
    /// Configure in `autumn.toml`:
    ///
    /// ```toml
    /// [auth.lockout]
    /// enabled = true          # set to false to disable (e.g. when using external policy)
    /// threshold = 10          # failed attempts before lockout
    /// window_secs = 60        # sliding window for counting failures
    /// cooloff_secs = 900      # lock duration in seconds (15 minutes)
    /// ```
    ///
    /// Set `threshold = 0` or `enabled = false` to disable lockout entirely and
    /// restore pre-lockout behaviour for apps with a stronger external policy.
    #[serde(default)]
    pub lockout: LockoutConfig,

    /// Step-up ("sudo mode") authentication configuration.
    ///
    /// Controls the global default freshness window for `#[step_up]`-protected
    /// routes. Individual routes can override the default with
    /// `#[step_up(max_age = "Nm")]`.
    ///
    /// Configure in `autumn.toml`:
    ///
    /// ```toml
    /// [auth.step_up]
    /// default_max_age_secs = 300  # 5 minutes (default)
    /// ```
    #[serde(default)]
    pub step_up: StepUpConfig,

    /// Active-session tracking and revocation policy (issue #819).
    ///
    /// Controls whether credential-changing events (password change, TOTP
    /// enrollment/disable, `WebAuthn` key add/remove) revoke all *other*
    /// login sessions (default: on), and how often `last_seen_at` is
    /// written per session.
    ///
    /// Configure in `autumn.toml`:
    ///
    /// ```toml
    /// [auth.sessions]
    /// revoke_on_credential_change = true
    /// last_seen_update_secs = 60
    /// ```
    #[serde(default)]
    pub sessions: SessionTrackingConfig,

    /// Password policy: length, weak-password rejection, context-similarity,
    /// and optional Have I Been Pwned (HIBP) breach checking.
    ///
    /// Configure in `autumn.toml`:
    ///
    /// ```toml
    /// [auth.password]
    /// min_length = 8
    /// reject_common = true
    /// breach_check = "off"  # "off" | "fail_open" | "fail_closed"
    /// ```
    #[serde(default)]
    pub password: PasswordConfig,

    /// Persistent "remember-me" login policy (issue #1397).
    ///
    /// Controls the rotating, revocable remember-me tokens issued alongside a
    /// session on login. Each credential is a `(series, token)` pair with the
    /// token rotated on every use for theft detection.
    ///
    /// Configure in `autumn.toml`:
    ///
    /// ```toml
    /// [auth.remember]
    /// enabled = true             # issue remember cookies on login (default)
    /// duration_secs = 2592000    # cookie lifetime in seconds (30 days)
    /// cookie_name = "autumn.remember"
    /// ```
    #[serde(default)]
    pub remember: RememberConfig,

    /// Passwordless magic-link login policy (issue #1737).
    ///
    /// Controls the one-time sign-in link lifetime and the per-email re-mint
    /// cooldown for the routes emitted by `autumn generate auth --magic-link`.
    ///
    /// Configure in `autumn.toml`:
    ///
    /// ```toml
    /// [auth.magic_link]
    /// ttl_minutes = 15          # link lifetime; keep ≤ 15 min for a tight window
    /// email_cooldown_secs = 60  # per-email re-mint cooldown (email-bomb throttle)
    /// ```
    #[serde(default)]
    pub magic_link: MagicLinkConfig,
}

/// Account lockout policy configuration.
///
/// Read from the `[auth.lockout]` section of `autumn.toml`.
/// All fields have safe production defaults.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct LockoutConfig {
    /// Whether account lockout is enabled (default: `true`).
    ///
    /// Set to `false` to disable lockout globally without removing the columns.
    #[serde(default = "default_lockout_enabled")]
    pub enabled: bool,

    /// Number of consecutive failed login attempts before an account is locked
    /// (default: `10`). Set to `0` to disable lockout.
    #[serde(default = "default_lockout_threshold")]
    pub threshold: i32,

    /// Sliding window in seconds over which `threshold` failures trigger lockout
    /// (default: `60`). Reserved for future per-window counting; current
    /// implementation counts all failures since the last successful login.
    #[serde(default = "default_lockout_window_secs")]
    pub window_secs: u64,

    /// Cool-off period in seconds before a locked account is automatically
    /// unlocked (default: `900`, i.e. 15 minutes). An account also unlocks
    /// immediately on the first successful login after cool-off elapses.
    #[serde(default = "default_lockout_cooloff_secs")]
    pub cooloff_secs: u64,
}

const fn default_lockout_enabled() -> bool {
    true
}

const fn default_lockout_threshold() -> i32 {
    10
}

const fn default_lockout_window_secs() -> u64 {
    60
}

const fn default_lockout_cooloff_secs() -> u64 {
    900
}

impl Default for LockoutConfig {
    fn default() -> Self {
        Self {
            enabled: default_lockout_enabled(),
            threshold: default_lockout_threshold(),
            window_secs: default_lockout_window_secs(),
            cooloff_secs: default_lockout_cooloff_secs(),
        }
    }
}
/// Step-up authentication configuration.
///
/// Read from the `[auth.step_up]` section of `autumn.toml`.
/// All fields have safe defaults.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct StepUpConfig {
    /// Maximum age (in seconds) of the `last_strong_auth_at` session claim
    /// before the user must re-authenticate (default: `300`, i.e. 5 minutes).
    ///
    /// Individual routes can override this with
    /// `#[step_up(max_age = "Nm")]`.
    #[serde(default = "default_step_up_max_age_secs")]
    pub default_max_age_secs: u64,
}

const fn default_step_up_max_age_secs() -> u64 {
    crate::step_up::DEFAULT_MAX_AGE_SECS
}

impl Default for StepUpConfig {
    fn default() -> Self {
        Self {
            default_max_age_secs: crate::step_up::DEFAULT_MAX_AGE_SECS,
        }
    }
}

/// Active-session tracking configuration (issue #819).
///
/// Read from the `[auth.sessions]` section of `autumn.toml`. Used by the
/// session-management machinery emitted by `autumn generate auth`: a
/// persisted row per login session, a device list at `/account/sessions`,
/// and per-session / bulk revocation.
///
/// ```toml
/// [auth.sessions]
/// revoke_on_credential_change = true  # default
/// last_seen_update_secs = 60          # default
/// ```
#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct SessionTrackingConfig {
    /// Revoke all *other* login sessions when credentials change —
    /// password change/reset, TOTP enrollment or disable, and `WebAuthn`
    /// key add/remove (default: `true`).
    ///
    /// Leave this on unless an external policy handles credential-change
    /// hygiene: it is the standard response to credential theft.
    #[serde(default = "default_true_flag")]
    pub revoke_on_credential_change: bool,

    /// Minimum number of seconds between `last_seen_at` writes for a given
    /// session (default: `60`).
    ///
    /// Bounds write amplification: authenticated requests inside the window
    /// skip the `UPDATE`, so a busy session costs at most one write per
    /// window rather than one per request.
    #[serde(default = "default_last_seen_update_secs")]
    pub last_seen_update_secs: u64,
}

const fn default_true_flag() -> bool {
    true
}

const fn default_last_seen_update_secs() -> u64 {
    60
}

impl Default for SessionTrackingConfig {
    fn default() -> Self {
        Self {
            revoke_on_credential_change: true,
            last_seen_update_secs: default_last_seen_update_secs(),
        }
    }
}

/// Passwordless magic-link login configuration (issue #1737).
///
/// Read from the `[auth.magic_link]` section of `autumn.toml`. Consumed by the
/// routes emitted by `autumn generate auth --magic-link` via `state.config_arc()`.
/// All fields have safe production defaults.
///
/// ```toml
/// [auth.magic_link]
/// ttl_minutes = 15          # default
/// email_cooldown_secs = 60  # default
/// ```
#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct MagicLinkConfig {
    /// One-time sign-in link lifetime, in minutes (default: `15`).
    ///
    /// Keep this at `15` or less: a magic link is a bearer credential, so a
    /// tight expiry window bounds the blast radius of a leaked link (e.g. via a
    /// forwarded email or a shared inbox). Raise it only with that tradeoff in
    /// mind.
    ///
    /// Unsigned: a negative `ttl_minutes` in `autumn.toml` fails deserialization
    /// (a negative TTL would mint already-expired tokens, breaking login).
    #[serde(default = "default_magic_link_ttl_minutes")]
    pub ttl_minutes: u64,

    /// Per-email cooldown, in seconds (default: `60`).
    ///
    /// `POST /login/magic` skips minting a fresh token when an unexpired,
    /// unconsumed token was already issued for the account within this window —
    /// throttling email-bombing a single address even from rotating IPs (the
    /// per-IP limit is enforced separately by `#[throttle]`).
    ///
    /// Unsigned: a negative `email_cooldown_secs` in `autumn.toml` fails
    /// deserialization. A negative value would push the cooldown window start
    /// into the future, so the "outstanding token" lookup would never match and
    /// every request would re-mint and re-send — silently defeating the
    /// email-bomb throttle.
    #[serde(default = "default_magic_link_email_cooldown_secs")]
    pub email_cooldown_secs: u64,
}

const fn default_magic_link_ttl_minutes() -> u64 {
    15
}

const fn default_magic_link_email_cooldown_secs() -> u64 {
    60
}

impl Default for MagicLinkConfig {
    fn default() -> Self {
        Self {
            ttl_minutes: default_magic_link_ttl_minutes(),
            email_cooldown_secs: default_magic_link_email_cooldown_secs(),
        }
    }
}

/// `WebAuthn` / passkey Relying Party configuration.
///
/// Read from the `[auth.webauthn]` section of `autumn.toml`.
#[cfg(feature = "webauthn")]
#[derive(Debug, Clone, serde::Deserialize)]
pub struct WebAuthnConfig {
    /// The Relying Party ID (typically the domain, e.g. `"example.com"`).
    #[serde(default = "default_rp_id")]
    pub rp_id: String,
    /// A human-readable name for the Relying Party shown in authenticator dialogs.
    #[serde(default = "default_rp_name")]
    pub rp_name: String,
    /// The full origin of the Relying Party (e.g. `"https://example.com"`).
    #[serde(default = "default_rp_origin")]
    pub rp_origin: String,
}

#[cfg(feature = "webauthn")]
impl Default for WebAuthnConfig {
    fn default() -> Self {
        Self {
            rp_id: default_rp_id(),
            rp_name: default_rp_name(),
            rp_origin: default_rp_origin(),
        }
    }
}

#[cfg(feature = "webauthn")]
const fn default_rp_id() -> String {
    String::new()
}

#[cfg(feature = "webauthn")]
fn default_rp_name() -> String {
    "My App".to_owned()
}

#[cfg(feature = "webauthn")]
const fn default_rp_origin() -> String {
    String::new()
}

const fn default_bcrypt_cost() -> u32 {
    DEFAULT_BCRYPT_COST
}

fn default_session_key() -> String {
    "user_id".to_owned()
}

#[cfg(feature = "oauth2")]
const fn default_provider_scope() -> String {
    String::new()
}

#[cfg(feature = "oauth2")]
const OAUTH_HTTP_TIMEOUT_SECS: u64 = 15;

#[cfg(feature = "oauth2")]
/// `OAuth2` provider map loaded from `autumn.toml`.
///
/// Example:
///
/// ```toml
/// [auth.oauth2.github]
/// client_id = "..."
/// client_secret = "..."
/// authorize_url = "https://github.com/login/oauth/authorize"
/// token_url = "https://github.com/login/oauth/access_token"
/// userinfo_url = "https://api.github.com/user"
/// redirect_uri = "http://localhost:3000/auth/github/callback"
/// scope = "read:user user:email"
/// ```
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct OAuth2Config {
    /// Dynamic provider table keyed by provider name.
    #[serde(flatten)]
    pub providers: HashMap<String, OAuth2ProviderConfig>,
}

#[cfg(feature = "oauth2")]
/// A single OAuth2/OIDC provider configuration entry.
///
/// `Debug` hides `client_secret`.
#[derive(Clone, serde::Deserialize)]
pub struct OAuth2ProviderConfig {
    /// The client ID provided by the `OAuth2` identity provider.
    #[serde(default)]
    pub client_id: String,
    /// The client secret provided by the `OAuth2` identity provider.
    #[serde(default)]
    pub client_secret: String,
    /// The authorization endpoint URL where users are redirected to authenticate.
    #[serde(default)]
    pub authorize_url: String,
    /// The token endpoint URL used to exchange an authorization code for tokens.
    #[serde(default)]
    pub token_url: String,
    /// The optional userinfo endpoint URL used to fetch profile details.
    #[serde(default)]
    pub userinfo_url: Option<String>,
    /// The local redirect URI registered with the identity provider (e.g., `http://localhost/auth/callback`).
    #[serde(default)]
    pub redirect_uri: String,
    /// The requested scope string (e.g., `openid profile email`).
    #[serde(default = "default_provider_scope")]
    pub scope: String,
    /// Expected OIDC issuer (`iss`) used for ID token validation.
    #[serde(default)]
    pub issuer: Option<String>,
    /// JWKS endpoint URL used to verify ID token signatures.
    #[serde(default)]
    pub jwks_url: Option<String>,
    /// OIDC discovery base URL (e.g. `https://accounts.google.com`).
    ///
    /// When set, the framework appends `/.well-known/openid-configuration` and fetches
    /// the discovery document to populate `authorize_url`, `token_url`, `userinfo_url`,
    /// `jwks_url`, and `issuer` automatically. Explicit fields take precedence.
    #[serde(default)]
    pub discovery_url: Option<String>,
}

#[cfg(feature = "oauth2")]
impl std::fmt::Debug for OAuth2ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuth2ProviderConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &format_args!("<redacted>"))
            .field("authorize_url", &self.authorize_url)
            .field("token_url", &self.token_url)
            .field("userinfo_url", &self.userinfo_url)
            .field("redirect_uri", &self.redirect_uri)
            .field("scope", &self.scope)
            .field("issuer", &self.issuer)
            .field("jwks_url", &self.jwks_url)
            .field("discovery_url", &self.discovery_url)
            .finish()
    }
}

#[cfg(feature = "oauth2")]
/// Policy for linking an OAuth2/OIDC identity to a local user account.
///
/// Configured under `[auth]` in `autumn.toml`:
///
/// ```toml
/// [auth]
/// oauth_linking_policy = "create_account"   # default
/// # or
/// oauth_linking_policy = "require_local_signup_first"
/// ```
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OAuthLinkingPolicy {
    /// An unknown `OAuth2` identity automatically creates a new local account.
    /// This is the default for apps where social login is the primary sign-up path.
    #[default]
    CreateAccount,
    /// An unknown `OAuth2` identity returns a clear error unless the user already
    /// has a local account (linked separately). Choose this when social login is
    /// supplemental and you want explicit control over account creation.
    RequireLocalSignupFirst,
}

#[cfg(feature = "oauth2")]
/// Returns a pre-populated [`OAuth2ProviderConfig`] for well-known providers.
///
/// `client_id`, `client_secret`, and `redirect_uri` are left empty and must be
/// supplied by the application from `autumn.toml` or environment variables.
///
/// # Supported providers
///
/// | Key | Protocol | Notes |
/// |-----|----------|-------|
/// | `google` | OIDC | Uses `discovery_url`; scopes: `openid profile email` |
/// | `github` | `OAuth2` | Userinfo endpoint; no OIDC discovery |
/// | `microsoft` | OIDC | Uses `discovery_url` (common tenant); scopes: `openid profile email` |
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::auth::provider_preset;
/// if let Some(mut preset) = provider_preset("google") {
///     preset.client_id = std::env::var("GOOGLE_CLIENT_ID").unwrap_or_default();
///     preset.client_secret = std::env::var("GOOGLE_CLIENT_SECRET").unwrap_or_default();
///     preset.redirect_uri = "http://localhost:3000/auth/google/callback".into();
/// }
/// ```
#[must_use]
pub fn provider_preset(name: &str) -> Option<OAuth2ProviderConfig> {
    match name {
        "google" => Some(OAuth2ProviderConfig {
            client_id: String::new(),
            client_secret: String::new(),
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            userinfo_url: Some("https://openidconnect.googleapis.com/v1/userinfo".into()),
            redirect_uri: String::new(),
            scope: "openid profile email".into(),
            issuer: Some("https://accounts.google.com".into()),
            jwks_url: Some("https://www.googleapis.com/oauth2/v3/certs".into()),
            discovery_url: Some("https://accounts.google.com".into()),
        }),
        "github" => Some(OAuth2ProviderConfig {
            client_id: String::new(),
            client_secret: String::new(),
            authorize_url: "https://github.com/login/oauth/authorize".into(),
            token_url: "https://github.com/login/oauth/access_token".into(),
            userinfo_url: Some("https://api.github.com/user".into()),
            redirect_uri: String::new(),
            scope: "read:user user:email".into(),
            issuer: None,
            jwks_url: None,
            discovery_url: None,
        }),
        "microsoft" => Some(OAuth2ProviderConfig {
            client_id: String::new(),
            client_secret: String::new(),
            authorize_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            userinfo_url: None,
            redirect_uri: String::new(),
            scope: "openid profile email".into(),
            // `common` is a routing alias: its ID tokens carry a tenant-specific `iss`
            // (`https://login.microsoftonline.com/{tid}/v2.0`) that fails validation against this
            // issuer. Single-tenant apps: replace `common` with the tenant ID. Multi-tenant apps:
            // use `organizations` or `consumers` and set `issuer` from the `tid` claim.
            issuer: Some("https://login.microsoftonline.com/common/v2.0".into()),
            jwks_url: Some("https://login.microsoftonline.com/common/discovery/v2.0/keys".into()),
            discovery_url: Some("https://login.microsoftonline.com/common/v2.0".into()),
        }),
        _ => None,
    }
}

#[cfg(feature = "oauth2")]
/// Query extractor payload for `OAuth2` callback handlers.
///
/// `Debug` hides `code` and `state`.
#[derive(Clone, Deserialize)]
pub struct OAuth2Callback {
    /// The authorization code returned by the provider.
    pub code: String,
    /// The anti-CSRF state token passed during the authorization request.
    pub state: String,
}

#[cfg(feature = "oauth2")]
/// Identity information extracted from an OIDC ID token or userinfo endpoint.
#[derive(Debug, Clone)]
pub struct OidcIdentity {
    /// The primary subject identifier (`sub` claim) representing the user.
    pub subject: String,
    /// The user's email address, if available in the claims.
    pub email: Option<String>,
    /// The user's full name, if available in the claims.
    pub name: Option<String>,
    /// The user's preferred username or nickname, if available in the claims.
    pub preferred_username: Option<String>,
    /// The raw JSON claims extracted from the token or userinfo response.
    pub raw_claims: serde_json::Value,
}

#[cfg(feature = "oauth2")]
impl std::fmt::Debug for OAuth2Callback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuth2Callback")
            .field("code", &format_args!("<redacted>"))
            .field("state", &format_args!("<redacted>"))
            .finish()
    }
}

#[cfg(feature = "oauth2")]
#[derive(Deserialize)]
struct OAuth2TokenResponse {
    access_token: String,
    #[allow(dead_code)]
    token_type: Option<String>,
    id_token: Option<String>,
}

#[cfg(feature = "oauth2")]
impl std::fmt::Debug for OAuth2TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuth2TokenResponse")
            .field("access_token", &format_args!("<redacted>"))
            .field("token_type", &self.token_type)
            .field(
                "id_token",
                &self.id_token.as_ref().map(|_| format_args!("<redacted>")),
            )
            .finish()
    }
}

#[cfg(feature = "oauth2")]
/// Build an `OAuth2` authorization URL and persist anti-CSRF state + nonce in session.
///
/// PKCE (S256) is always enabled: a `code_verifier` is generated, stored in the
/// session, and the corresponding `code_challenge` is added to the URL.
///
/// # Errors
///
/// Returns an error if `authorize_url` is not a valid URL.
pub async fn oauth2_authorize_url(
    session: &crate::session::Session,
    provider_name: &str,
    provider: &OAuth2ProviderConfig,
) -> crate::AutumnResult<String> {
    use base64::Engine as _;
    use sha2::Digest as _;

    let state = uuid::Uuid::new_v4().to_string();
    let nonce = uuid::Uuid::new_v4().to_string();

    // PKCE S256 (RFC 7636).
    let mut verifier_bytes = [0u8; 32];
    getrandom::fill(&mut verifier_bytes).map_err(|e| {
        crate::AutumnError::service_unavailable_msg(format!("pkce rng failed: {e}"))
    })?;
    let code_verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_bytes);
    // code_challenge = BASE64URL(SHA256(ASCII(code_verifier)))
    let digest = sha2::Sha256::digest(code_verifier.as_bytes());
    let code_challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);

    session
        .insert(format!("oauth2:{provider_name}:state"), state.clone())
        .await;
    session
        .insert(format!("oauth2:{provider_name}:nonce"), nonce.clone())
        .await;
    session
        .insert(
            format!("oauth2:{provider_name}:code_verifier"),
            code_verifier,
        )
        .await;

    let mut url = Url::parse(&provider.authorize_url)
        .map_err(|e| crate::AutumnError::bad_request_msg(format!("invalid authorize_url: {e}")))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", &provider.client_id);
        q.append_pair("redirect_uri", &provider.redirect_uri);
        if !provider.scope.trim().is_empty() {
            q.append_pair("scope", &provider.scope);
        }
        q.append_pair("state", &state);
        q.append_pair("nonce", &nonce);
        q.append_pair("code_challenge", &code_challenge);
        q.append_pair("code_challenge_method", "S256");
    }
    Ok(url.into())
}

#[cfg(feature = "oauth2")]
/// Exchange callback code for tokens, validate state/nonce, and return OIDC identity.
///
/// On success this method rotates the session ID (preventing session fixation) and
/// writes `auth_provider` to the session. It does **not** set the application
/// session key — callers are responsible for resolving or creating a local user
/// account and then calling `session.insert(session_key, local_user_id)`.
///
/// The PKCE `code_verifier` is read from the session (stored by
/// [`oauth2_authorize_url`]) and included in the token exchange for every
/// provider, regardless of whether the provider is confidential or public.
///
/// # Errors
///
/// Returns an error when callback state/nonce validation fails, token exchange
/// fails, ID token/userinfo payloads are invalid, or identity extraction fails.
pub async fn oauth2_finish_login(
    session: &crate::session::Session,
    provider_name: &str,
    provider: &OAuth2ProviderConfig,
    callback: &OAuth2Callback,
) -> crate::AutumnResult<OidcIdentity> {
    validate_callback_state(session, provider_name, callback).await?;
    let code_verifier = session
        .remove(&format!("oauth2:{provider_name}:code_verifier"))
        .await
        .ok_or_else(|| {
            crate::AutumnError::unauthorized_msg("oauth2 code_verifier missing from session")
        })?;
    let token = exchange_oauth2_token(provider, callback, code_verifier).await?;
    let (claims, source) = load_identity_claims(provider, &token).await?;
    validate_oidc_nonce(session, provider_name, &claims, source).await?;
    let subject = extract_subject(&claims, source)?;
    finalize_oauth2_session(session, provider_name, subject, claims).await
}

#[cfg(feature = "oauth2")]
async fn validate_callback_state(
    session: &crate::session::Session,
    provider_name: &str,
    callback: &OAuth2Callback,
) -> crate::AutumnResult<()> {
    let state_key = format!("oauth2:{provider_name}:state");
    // Read without removing, so a callback with a wrong state cannot consume the real one and
    // break the pending legitimate redirect.
    let expected_state = session.get(&state_key).await.ok_or_else(|| {
        crate::AutumnError::unauthorized_msg("oauth2 state missing; restart login")
    })?;
    if subtle::ConstantTimeEq::ct_eq(expected_state.as_bytes(), callback.state.as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(crate::AutumnError::unauthorized_msg(
            "oauth2 state mismatch",
        ));
    }
    // Remove the state only after a successful constant-time match.
    session.remove(&state_key).await;
    Ok(())
}

#[cfg(feature = "oauth2")]
async fn exchange_oauth2_token(
    provider: &OAuth2ProviderConfig,
    callback: &OAuth2Callback,
    code_verifier: String,
) -> crate::AutumnResult<OAuth2TokenResponse> {
    let form_fields: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", callback.code.clone()),
        ("redirect_uri", provider.redirect_uri.clone()),
        ("client_id", provider.client_id.clone()),
        ("client_secret", provider.client_secret.clone()),
        ("code_verifier", code_verifier),
    ];
    let token_response = oauth_http_client()?
        .post(&provider.token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&form_fields)
        .send()
        .await
        .map_err(|e| {
            crate::AutumnError::service_unavailable_msg(format!("token request failed: {e}"))
        })?
        .error_for_status()
        .map_err(|e| crate::AutumnError::unauthorized_msg(format!("token exchange failed: {e}")))?;

    let token_content_type = token_response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let token_body = token_response.text().await.map_err(|e| {
        crate::AutumnError::bad_request_msg(format!("invalid token response body: {e}"))
    })?;
    parse_oauth2_token_response(token_content_type.as_deref(), &token_body)
}

#[cfg(feature = "oauth2")]
async fn load_identity_claims(
    provider: &OAuth2ProviderConfig,
    token: &OAuth2TokenResponse,
) -> crate::AutumnResult<(serde_json::Value, IdentitySource)> {
    if let Some(id_token) = token.id_token.as_deref() {
        return Ok((
            validate_and_decode_id_token(id_token, provider).await?,
            IdentitySource::IdToken,
        ));
    }
    if let Some(userinfo_url) = &provider.userinfo_url {
        let claims = oauth_http_client()?
            .get(userinfo_url)
            .header(
                reqwest::header::USER_AGENT,
                concat!("autumn-web/", env!("CARGO_PKG_VERSION")),
            )
            .bearer_auth(&token.access_token)
            .send()
            .await
            .map_err(|e| {
                crate::AutumnError::service_unavailable_msg(format!("userinfo request failed: {e}"))
            })?
            .error_for_status()
            .map_err(|e| crate::AutumnError::unauthorized_msg(format!("userinfo failed: {e}")))?
            .json()
            .await
            .map_err(|e| {
                crate::AutumnError::bad_request_msg(format!("invalid userinfo payload: {e}"))
            })?;
        return Ok((claims, IdentitySource::UserInfo));
    }
    Err(crate::AutumnError::bad_request_msg(
        "provider must return id_token or configure userinfo_url",
    ))
}

#[cfg(feature = "oauth2")]
async fn validate_oidc_nonce(
    session: &crate::session::Session,
    provider_name: &str,
    claims: &serde_json::Value,
    source: IdentitySource,
) -> crate::AutumnResult<()> {
    let nonce_key = format!("oauth2:{provider_name}:nonce");
    let stored_nonce = session.remove(&nonce_key).await;
    if source == IdentitySource::IdToken {
        // A missing nonce is an error, not a skip, to prevent replay and mix-up attacks.
        let expected_nonce = stored_nonce.ok_or_else(|| {
            crate::AutumnError::unauthorized_msg("oauth2 nonce missing from session")
        })?;
        let actual_nonce = claims
            .get("nonce")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| crate::AutumnError::unauthorized_msg("missing oidc nonce claim"))?;
        if subtle::ConstantTimeEq::ct_eq(expected_nonce.as_bytes(), actual_nonce.as_bytes())
            .unwrap_u8()
            != 1
        {
            return Err(crate::AutumnError::unauthorized_msg("oidc nonce mismatch"));
        }
    }
    Ok(())
}

#[cfg(feature = "oauth2")]
async fn finalize_oauth2_session(
    session: &crate::session::Session,
    provider_name: &str,
    subject: String,
    claims: serde_json::Value,
) -> crate::AutumnResult<OidcIdentity> {
    // Callers set the app's session key after resolving or creating the local user.
    session.insert("auth_provider", provider_name).await;
    session.rotate_id().await;
    Ok(OidcIdentity {
        subject,
        email: claims
            .get("email")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        name: claims
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        preferred_username: claims
            .get("preferred_username")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        raw_claims: claims,
    })
}

#[cfg(feature = "oauth2")]
fn parse_oauth2_token_response(
    content_type: Option<&str>,
    body: &str,
) -> crate::AutumnResult<OAuth2TokenResponse> {
    let looks_like_json = content_type.is_some_and(|v| v.contains("application/json"))
        || body.trim_start().starts_with('{');
    if looks_like_json {
        return serde_json::from_str(body).map_err(|e| {
            crate::AutumnError::bad_request_msg(format!("invalid json token response: {e}"))
        });
    }

    let mut access_token = None;
    let mut token_type = None;
    let mut id_token = None;

    for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
        match k.as_ref() {
            "access_token" => access_token = Some(v.into_owned()),
            "token_type" => token_type = Some(v.into_owned()),
            "id_token" => id_token = Some(v.into_owned()),
            _ => {}
        }
    }

    let access_token = access_token.ok_or_else(|| {
        crate::AutumnError::bad_request_msg("token response missing access_token")
    })?;

    Ok(OAuth2TokenResponse {
        access_token,
        token_type,
        id_token,
    })
}

#[cfg(feature = "oauth2")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdentitySource {
    IdToken,
    UserInfo,
}

#[cfg(feature = "oauth2")]
fn extract_subject(
    claims: &serde_json::Value,
    source: IdentitySource,
) -> crate::AutumnResult<String> {
    if let Some(sub) = claims.get("sub").and_then(serde_json::Value::as_str) {
        return Ok(sub.to_owned());
    }

    if source == IdentitySource::UserInfo {
        if let Some(id) = claims.get("id").and_then(serde_json::Value::as_i64) {
            return Ok(id.to_string());
        }
        if let Some(id) = claims.get("id").and_then(serde_json::Value::as_str) {
            return Ok(id.to_owned());
        }
        return Err(crate::AutumnError::bad_request_msg(
            "missing identity claim: expected sub or id from userinfo",
        ));
    }

    Err(crate::AutumnError::bad_request_msg("missing sub claim"))
}

/// Returns the set of signature algorithms a given JWKS key is allowed to
/// verify. The set is derived from trusted key material only (the JWK's
/// declared `alg`, or failing that its key type), never from the untrusted
/// token header. Symmetric algorithms are always rejected: OIDC `id_token`s are
/// verified against public JWKS keys, and accepting HS* here would enable
/// algorithm-confusion forgeries.
#[cfg(feature = "oauth2")]
fn jwk_allowed_algorithms(
    jwk: &jsonwebtoken::jwk::Jwk,
) -> crate::AutumnResult<Vec<jsonwebtoken::Algorithm>> {
    use jsonwebtoken::Algorithm;
    use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, KeyAlgorithm};

    // If the JWKS entry declares an algorithm, it is the only one accepted.
    if let Some(key_alg) = jwk.common.key_algorithm {
        let alg = match key_alg {
            KeyAlgorithm::RS256 => Algorithm::RS256,
            KeyAlgorithm::RS384 => Algorithm::RS384,
            KeyAlgorithm::RS512 => Algorithm::RS512,
            KeyAlgorithm::PS256 => Algorithm::PS256,
            KeyAlgorithm::PS384 => Algorithm::PS384,
            KeyAlgorithm::PS512 => Algorithm::PS512,
            KeyAlgorithm::ES256 => Algorithm::ES256,
            KeyAlgorithm::ES384 => Algorithm::ES384,
            KeyAlgorithm::EdDSA => Algorithm::EdDSA,
            // Symmetric (HS*) and encryption algorithms never verify an id_token against a JWKS.
            other => {
                return Err(crate::AutumnError::unauthorized_msg(format!(
                    "jwk algorithm {other} not allowed for id_token verification"
                )));
            }
        };
        return Ok(vec![alg]);
    }

    // Otherwise allow the asymmetric signature algorithms that fit the key type.
    match &jwk.algorithm {
        AlgorithmParameters::RSA(_) => Ok(vec![
            Algorithm::RS256,
            Algorithm::RS384,
            Algorithm::RS512,
            Algorithm::PS256,
            Algorithm::PS384,
            Algorithm::PS512,
        ]),
        AlgorithmParameters::EllipticCurve(params) => match params.curve {
            EllipticCurve::P256 => Ok(vec![Algorithm::ES256]),
            EllipticCurve::P384 => Ok(vec![Algorithm::ES384]),
            ref other => Err(crate::AutumnError::unauthorized_msg(format!(
                "unsupported jwk curve {other:?} for id_token verification"
            ))),
        },
        AlgorithmParameters::OctetKeyPair(_) => Ok(vec![Algorithm::EdDSA]),
        AlgorithmParameters::OctetKey(_) => Err(crate::AutumnError::unauthorized_msg(
            "symmetric jwk not allowed for id_token verification",
        )),
        // `Other` (an unknown `kty`) and future variants of this `#[non_exhaustive]` enum: fail
        // closed rather than guess an algorithm family.
        _ => Err(crate::AutumnError::unauthorized_msg(
            "unsupported jwk key type for id_token verification",
        )),
    }
}

#[cfg(feature = "oauth2")]
async fn validate_and_decode_id_token(
    token: &str,
    provider: &OAuth2ProviderConfig,
) -> crate::AutumnResult<serde_json::Value> {
    let issuer = provider
        .issuer
        .as_deref()
        .ok_or_else(|| crate::AutumnError::bad_request_msg("provider.issuer required for oidc"))?;
    let jwks_url = provider.jwks_url.as_deref().ok_or_else(|| {
        crate::AutumnError::bad_request_msg("provider.jwks_url required for oidc")
    })?;

    let header = jsonwebtoken::decode_header(token).map_err(|e| {
        crate::AutumnError::unauthorized_msg(format!("invalid id_token header: {e}"))
    })?;
    let kid = header
        .kid
        .as_deref()
        .ok_or_else(|| crate::AutumnError::unauthorized_msg("id_token header missing kid"))?;
    let alg = header.alg;

    let jwks: JwkSet = oauth_http_client()?
        .get(jwks_url)
        .send()
        .await
        .map_err(|e| {
            crate::AutumnError::service_unavailable_msg(format!("jwks request failed: {e}"))
        })?
        .error_for_status()
        .map_err(|e| crate::AutumnError::unauthorized_msg(format!("jwks fetch failed: {e}")))?
        .json()
        .await
        .map_err(|e| crate::AutumnError::bad_request_msg(format!("invalid jwks response: {e}")))?;

    let jwk = jwks
        .keys
        .iter()
        .find(|k| k.common.key_id.as_deref() == Some(kid))
        .ok_or_else(|| crate::AutumnError::unauthorized_msg("no jwk matched id_token kid"))?;
    let decoding_key = jsonwebtoken::DecodingKey::from_jwk(jwk)
        .map_err(|e| crate::AutumnError::unauthorized_msg(format!("invalid jwk key: {e}")))?;

    // Algorithm-confusion defense: the header's `alg` must be in the set pinned by the JWK.
    // Otherwise an attacker could forge an HS* token HMAC-signed with the public JWKS key.
    let allowed_algs = jwk_allowed_algorithms(jwk)?;
    if !allowed_algs.contains(&alg) {
        return Err(crate::AutumnError::unauthorized_msg(format!(
            "id_token alg {alg:?} not permitted by matching jwk"
        )));
    }
    let mut validation = jsonwebtoken::Validation::new(alg);
    validation.algorithms = allowed_algs;
    let mut issuers = vec![issuer.to_owned()];
    let is_multi_tenant = issuer.contains("/common/")
        || issuer.contains("/organizations/")
        || issuer.contains("/consumers/");
    if let (true, true, Some(payload_b64)) = (
        issuer.contains("login.microsoftonline.com"),
        is_multi_tenant,
        token.split('.').nth(1),
    ) {
        use base64::Engine as _;
        let extract_microsoft_iss = || -> Option<String> {
            let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload_b64)
                .ok()?;
            let claims: serde_json::Value = serde_json::from_slice(&payload_bytes).ok()?;
            let unverified_iss = claims.get("iss")?.as_str()?;
            if unverified_iss.starts_with("https://login.microsoftonline.com/")
                && unverified_iss.ends_with("/v2.0")
            {
                Some(unverified_iss.to_owned())
            } else {
                None
            }
        };
        if let Some(unverified_iss) = extract_microsoft_iss() {
            issuers.push(unverified_iss);
        }
    }
    let issuer_refs: Vec<&str> = issuers.iter().map(String::as_str).collect();
    validation.set_issuer(&issuer_refs);
    validation.set_audience(std::slice::from_ref(&provider.client_id));
    validation.required_spec_claims = ["exp", "iss", "aud", "sub"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    validation.validate_exp = true;
    validation.validate_nbf = true;

    let claims = jsonwebtoken::decode::<serde_json::Value>(token, &decoding_key, &validation)
        .map_err(|e| crate::AutumnError::unauthorized_msg(format!("invalid id_token: {e}")))?;
    Ok(claims.claims)
}

#[cfg(feature = "oauth2")]
#[derive(Clone)]
pub struct HttpClient {
    inner: reqwest::Client,
}

#[cfg(feature = "oauth2")]
pub struct HttpRequestBuilder {
    client: reqwest::Client,
    builder: reqwest::RequestBuilder,
}

#[cfg(feature = "oauth2")]
#[allow(
    clippy::must_use_candidate,
    clippy::missing_const_for_fn,
    clippy::return_self_not_must_use,
    clippy::missing_errors_doc,
    clippy::redundant_closure_for_method_calls
)]
impl HttpClient {
    #[must_use]
    pub const fn new(inner: reqwest::Client) -> Self {
        Self { inner }
    }

    #[must_use]
    pub fn post(&self, url: &str) -> HttpRequestBuilder {
        HttpRequestBuilder {
            client: self.inner.clone(),
            builder: self.inner.post(url),
        }
    }

    #[must_use]
    pub fn get(&self, url: &str) -> HttpRequestBuilder {
        HttpRequestBuilder {
            client: self.inner.clone(),
            builder: self.inner.get(url),
        }
    }
}

#[cfg(feature = "oauth2")]
#[allow(
    clippy::must_use_candidate,
    clippy::missing_const_for_fn,
    clippy::return_self_not_must_use,
    clippy::missing_errors_doc,
    clippy::redundant_closure_for_method_calls
)]
impl HttpRequestBuilder {
    #[must_use]
    pub fn header<K, V>(mut self, key: K, value: V) -> Self
    where
        reqwest::header::HeaderName: TryFrom<K>,
        <reqwest::header::HeaderName as TryFrom<K>>::Error: Into<http::Error>,
        reqwest::header::HeaderValue: TryFrom<V>,
        <reqwest::header::HeaderValue as TryFrom<V>>::Error: Into<http::Error>,
    {
        self.builder = self.builder.header(key, value);
        self
    }

    #[must_use]
    pub fn bearer_auth<T>(mut self, token: T) -> Self
    where
        T: std::fmt::Display,
    {
        self.builder = self.builder.bearer_auth(token);
        self
    }

    #[must_use]
    pub fn form<T: serde::Serialize + ?Sized>(mut self, form: &T) -> Self {
        self.builder = self.builder.form(form);
        self
    }

    /// Sends the request through the interceptor chain.
    ///
    /// # Errors
    ///
    /// Returns a `reqwest::Error` if building the request, sending the request, or
    /// intercepting the call fails.
    pub async fn send(self) -> Result<reqwest::Response, reqwest::Error> {
        let req = self.builder.build()?;
        let interceptors = crate::interceptor::ACTIVE_HTTP_INTERCEPTORS
            .try_with(Clone::clone)
            .unwrap_or_default();
        run_http_chain(req, interceptors, self.client.clone(), 0).await
    }
}

#[cfg(feature = "oauth2")]
fn run_http_chain(
    req: reqwest::Request,
    interceptors: Vec<Arc<dyn crate::interceptor::HttpInterceptor>>,
    client: reqwest::Client,
    idx: usize,
) -> std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>
            + Send
            + 'static,
    >,
> {
    Box::pin(async move {
        if idx < interceptors.len() {
            let interceptor = interceptors[idx].clone();
            let next_interceptors = interceptors.clone();
            let next_client = client.clone();
            let next_fn = move |r: reqwest::Request| {
                run_http_chain(r, next_interceptors.clone(), next_client.clone(), idx + 1)
            };
            let fut = interceptor.intercept(req, &next_fn);
            fut.await
        } else {
            // This client is not the recorded outbound seam (#2351), so the egress guard sits at
            // the network call: a request an interceptor answers, or that fails to build, sends
            // nothing.
            #[cfg(feature = "reporting")]
            if let Err(refused) =
                crate::capsule::guard_egress("oauth2", req.method().as_str(), req.url().as_str())
            {
                return refused_oauth_request(&refused);
            }
            client.execute(req).await
        }
    })
}

/// The error a replay gives for an `OAuth2` call it refuses: a 503 response
/// made here, so nothing reaches the network.
#[cfg(all(feature = "oauth2", feature = "reporting"))]
fn refused_oauth_request(
    refused: &crate::capsule::UnrecordedEgress,
) -> Result<reqwest::Response, reqwest::Error> {
    tracing::warn!("{refused}");
    let mut response = http::Response::new(reqwest::Body::from(refused.to_string()));
    *response.status_mut() = http::StatusCode::SERVICE_UNAVAILABLE;
    reqwest::Response::from(response).error_for_status()
}

/// How long a connection to a provider stays open after its last request.
///
/// Shorter than the 60 s and more that servers and load balancers keep an idle
/// connection. A token request on a connection that the provider is closing
/// fails, and the authorization code in it is not sent again.
#[cfg(feature = "oauth2")]
const OAUTH_POOL_IDLE_TIMEOUT_SECS: u64 = 30;

/// The client of the last runtime that made an `OAuth2` request.
///
/// A new client has an empty connection pool, so a client per request opens a
/// new connection (and, for `https`, makes a new TLS handshake) for each of the
/// two requests of a login. The runtime is part of the entry because a pooled
/// connection is driven by the runtime that opened it, and does not answer when
/// that runtime does not run.
#[cfg(feature = "oauth2")]
static OAUTH_HTTP_CLIENT: std::sync::Mutex<Option<(tokio::runtime::Id, HttpClient)>> =
    std::sync::Mutex::new(None);

#[cfg(feature = "oauth2")]
fn oauth_http_client() -> crate::AutumnResult<HttpClient> {
    let runtime = tokio::runtime::Handle::current().id();
    let mut kept = OAUTH_HTTP_CLIENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((owner, client)) = kept.as_ref()
        && *owner == runtime
    {
        return Ok(client.clone());
    }
    let client = crate::reqwest_tls::client_builder()
        .timeout(Duration::from_secs(OAUTH_HTTP_TIMEOUT_SECS))
        .pool_idle_timeout(Duration::from_secs(OAUTH_POOL_IDLE_TIMEOUT_SECS))
        .build()
        .map_err(|e| {
            crate::AutumnError::service_unavailable_msg(format!(
                "failed to build oauth http client: {e}"
            ))
        })?;
    let client = HttpClient::new(client);
    *kept = Some((runtime, client.clone()));
    drop(kept);
    Ok(client)
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            bcrypt_cost: default_bcrypt_cost(),
            session_key: default_session_key(),
            #[cfg(feature = "oauth2")]
            oauth2: OAuth2Config::default(),
            #[cfg(feature = "oauth2")]
            oauth_linking_policy: OAuthLinkingPolicy::default(),
            #[cfg(feature = "webauthn")]
            webauthn: WebAuthnConfig::default(),
            lockout: LockoutConfig::default(),
            step_up: StepUpConfig::default(),
            sessions: SessionTrackingConfig::default(),
            password: PasswordConfig::default(),
            remember: RememberConfig::default(),
            magic_link: MagicLinkConfig::default(),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// API Token Authentication
// ─────────────────────────────────────────────────────────────────────────────

/// A verified token: the principal it authenticates plus the scopes it grants.
///
/// Returned by [`ApiTokenStore::verify_scoped`]. The granted `scopes` are flat
/// permission strings (e.g. `posts:read`, `posts:write`) and are threaded into
/// the policy layer so handlers can authorize on them via
/// [`crate::authorization::PolicyContext::has_scope`] and
/// `#[secured(scopes = [...])]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedToken {
    /// The principal the token authenticates (e.g. `user:42`, `service:ci`).
    pub principal_id: PrincipalId,
    /// Flat permission strings granted to this token.
    pub scopes: Vec<String>,
    /// Human-readable name supplied at mint time; used by [`ApiTokenStore::rotate`]
    /// to re-issue the replacement with the same name.
    pub name: String,
    /// Expiry carried through so [`ApiTokenStore::rotate`] can preserve it on
    /// the replacement token instead of issuing a non-expiring one.
    pub expires_at: Option<crate::time::Timestamp>,
}

// `PrincipalId` has no `Default`, so the empty token spells its id out.
impl Default for VerifiedToken {
    fn default() -> Self {
        Self {
            principal_id: PrincipalId::new(""),
            scopes: Vec::new(),
            name: String::new(),
            expires_at: None,
        }
    }
}

/// Non-secret metadata for an issued token, returned by
/// [`ApiTokenStore::list`].
///
/// **Never** carries the raw token or its hash — listing a principal's tokens
/// must not expose anything that could be replayed as a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenMetadata {
    /// Store-defined identifier (e.g. a `BIGSERIAL` id rendered as a string).
    pub id: String,
    /// Human-readable name supplied at mint time.
    pub name: String,
    /// The principal the token authenticates.
    pub principal_id: PrincipalId,
    /// Flat permission strings granted to this token.
    pub scopes: Vec<String>,
    /// When the token was issued.
    pub created_at: crate::time::Timestamp,
    /// Optional expiry; `None` means the token never expires.
    pub expires_at: Option<crate::time::Timestamp>,
    /// Last successful authentication, recorded on use.
    pub last_used_at: Option<crate::time::Timestamp>,
    /// Revocation timestamp; `None` means the token is still active.
    pub revoked_at: Option<crate::time::Timestamp>,
}

/// Parameters for minting a scoped token via
/// [`ApiTokenStore::issue_scoped`] / [`issue_scoped_api_token`].
#[derive(Debug, Clone)]
pub struct IssueTokenSpec<'a> {
    /// The principal the token authenticates.
    pub principal_id: &'a PrincipalId,
    /// Human-readable name (e.g. `ci`, `partner-integration`).
    pub name: &'a str,
    /// Flat permission strings to grant.
    pub scopes: &'a [String],
    /// Optional expiry; `None` mints a non-expiring token.
    pub expires_at: Option<crate::time::Timestamp>,
}

// `PrincipalId` has no `Default`; the empty spec borrows a static empty id.
impl Default for IssueTokenSpec<'_> {
    fn default() -> Self {
        Self {
            principal_id: principal_id::empty(),
            name: "",
            scopes: &[],
            expires_at: None,
        }
    }
}

/// Backend trait for storing and verifying API bearer tokens.
///
/// Implementations persist only the token hash — the raw token is never stored
/// at rest. The default backend for tests is [`InMemoryApiTokenStore`].
/// Production deployments should use a database-backed implementation.
///
/// All methods take `&self`; use interior mutability where write access is
/// needed.
///
/// # Scoped tokens
///
/// The original three methods (`issue` / `verify` / `revoke`) remain the
/// minimal contract. The scoped surface — [`issue_scoped`](Self::issue_scoped),
/// [`verify_scoped`](Self::verify_scoped), [`list`](Self::list), and
/// [`rotate`](Self::rotate) — is provided with **default implementations** that
/// delegate to the original three, so existing `impl ApiTokenStore` blocks keep
/// compiling unchanged. The built-in stores override them to carry names,
/// scopes, expiry, and `last_used_at`.
pub trait ApiTokenStore: Send + Sync + 'static {
    /// Issue a new token for `principal_id` and return the raw value.
    ///
    /// Only the hash is persisted. The raw token must be delivered to the
    /// caller immediately — it cannot be recovered later.
    fn issue<'a>(
        &'a self,
        principal_id: &'a PrincipalId,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<String>> + Send + 'a>>;

    /// Verify `raw_token` and return its principal ID, or `None` for unknown,
    /// revoked, or expired tokens.
    fn verify<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<PrincipalId>>> + Send + 'a>>;

    /// Revoke a token so that subsequent requests are rejected.
    fn revoke<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<()>> + Send + 'a>>;

    /// Issue a token carrying a name, scopes, and an optional expiry.
    ///
    /// The default implementation delegates to [`issue`](Self::issue),
    /// dropping the name/scopes/expiry — so legacy stores keep working while
    /// returning unscoped tokens. Stores that support scopes override this.
    fn issue_scoped<'a>(
        &'a self,
        spec: IssueTokenSpec<'a>,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<String>> + Send + 'a>> {
        Box::pin(async move { self.issue(spec.principal_id).await })
    }

    /// Verify `raw_token` and return the principal plus its granted scopes.
    ///
    /// The default implementation delegates to [`verify`](Self::verify) and
    /// yields an empty scope set, preserving legacy behavior.
    fn verify_scoped<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<VerifiedToken>>> + Send + 'a>> {
        Box::pin(async move {
            Ok(self
                .verify(raw_token)
                .await?
                .map(|principal_id| VerifiedToken {
                    principal_id,
                    scopes: Vec::new(),
                    name: String::new(),
                    expires_at: None,
                }))
        })
    }

    /// List non-secret metadata for every token belonging to `principal_id`.
    ///
    /// The default implementation returns an empty list (opt-in). Listing
    /// **never** exposes the raw token or its hash.
    fn list<'a>(
        &'a self,
        principal_id: &'a PrincipalId,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Vec<TokenMetadata>>> + Send + 'a>> {
        let _ = principal_id;
        Box::pin(async move { Ok(Vec::new()) })
    }

    /// Rotate `raw_token`: revoke it and issue a replacement carrying the same
    /// name and scopes, returning the new raw token (or `None` if the token
    /// was unknown).
    ///
    /// The default implementation reads the token's scopes via
    /// [`verify_scoped`](Self::verify_scoped), revokes it, then mints a fresh
    /// token with the same scopes.
    fn rotate<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
            match self.verify_scoped(raw_token).await? {
                Some(vt) => {
                    self.revoke(raw_token).await?;
                    let scopes = vt.scopes.clone();
                    let raw = self
                        .issue_scoped(IssueTokenSpec {
                            principal_id: &vt.principal_id,
                            name: &vt.name,
                            scopes: &scopes,
                            expires_at: vt.expires_at,
                        })
                        .await?;
                    Ok(Some(raw))
                }
                None => Ok(None),
            }
        })
    }
}

/// Compute the SHA-256 hash of a raw API token as a lowercase 64-char hex string.
///
/// The hash is deterministic: the same input always produces the same output.
/// Only the hash is ever stored; the raw token is never persisted.
///
/// # Examples
///
/// ```rust
/// use autumn_web::auth::hash_api_token;
///
/// let h = hash_api_token("my_token");
/// assert_eq!(h.len(), 64);
/// assert_eq!(h, hash_api_token("my_token")); // deterministic
/// ```
#[must_use]
pub fn hash_api_token(raw: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(raw.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Generate a 256-bit random raw API token as a lowercase hex string.
///
/// Uses two UUID v4 values (128 bits each) concatenated for a 64-char result.
#[must_use]
pub fn generate_raw_token() -> String {
    let u1 = uuid::Uuid::new_v4();
    let u2 = uuid::Uuid::new_v4();
    format!("{}{}", u1.simple(), u2.simple())
}

/// A token row held by [`InMemoryApiTokenStore`], keyed by token hash.
#[derive(Debug, Clone)]
struct StoredToken {
    id: u64,
    principal_id: PrincipalId,
    name: String,
    scopes: Vec<String>,
    created_at: crate::time::Timestamp,
    expires_at: Option<crate::time::Timestamp>,
    last_used_at: Option<crate::time::Timestamp>,
    revoked_at: Option<crate::time::Timestamp>,
}

/// In-memory API token store for development and testing.
///
/// Tokens are stored as SHA-256 hashes mapped to principal IDs inside a
/// `RwLock`-protected `HashMap`. **Not suitable for production** — state is
/// lost on restart and is not shared across processes.
///
/// # Examples
///
/// ```rust
/// use std::sync::Arc;
/// use autumn_web::auth::{ApiTokenStore, InMemoryApiTokenStore, PrincipalId};
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let store = Arc::new(InMemoryApiTokenStore::default());
/// let user = PrincipalId::new("user:1");
/// let token = store.issue(&user).await.unwrap();
/// assert_eq!(store.verify(&token).await.unwrap(), Some(user));
/// store.revoke(&token).await.unwrap();
/// assert_eq!(store.verify(&token).await.unwrap(), None);
/// # });
/// ```
#[derive(Clone)]
pub struct InMemoryApiTokenStore {
    // Keyed by token hash.
    tokens: Arc<std::sync::RwLock<std::collections::HashMap<String, StoredToken>>>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    clock: Arc<dyn crate::time::ClockSource>,
}

impl Default for InMemoryApiTokenStore {
    fn default() -> Self {
        Self {
            tokens: Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
            next_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            clock: Arc::new(crate::time::SystemClock),
        }
    }
}

impl InMemoryApiTokenStore {
    /// Replace the clock used to evaluate expiry and stamp `last_used_at`.
    ///
    /// Defaults to [`crate::time::SystemClock`]; tests pass a
    /// [`crate::time::FixedClock`] / [`crate::time::TickingClock`] to make
    /// expiry and usage timestamps deterministic.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn crate::time::ClockSource>) -> Self {
        self.clock = clock;
        self
    }

    /// Seed a known raw token for `principal_id`, returning the store for
    /// chaining.
    ///
    /// The raw value is hashed with [`hash_api_token`] and stored exactly like a
    /// minted token, so it resolves through the same [`ApiTokenStore::verify`] /
    /// [`ApiTokenStore::verify_scoped`] path as a minted one — there is no second
    /// verification code path. This exists for the dev / single-tenant case where
    /// the server's bearer token comes from an env var and the operator pastes
    /// that same value into their MCP client config. **Not suitable for
    /// production** — a database-backed [`ApiTokenStore`] remains the production
    /// answer.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use autumn_web::auth::{ApiTokenStore, InMemoryApiTokenStore, PrincipalId};
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let store = InMemoryApiTokenStore::default().with_token("dev-token", "user:dev");
    /// assert_eq!(
    ///     store.verify("dev-token").await.unwrap(),
    ///     Some(PrincipalId::new("user:dev"))
    /// );
    /// # });
    /// ```
    #[must_use]
    pub fn with_token(self, raw_token: &str, principal_id: impl Into<PrincipalId>) -> Self {
        self.with_scoped_token(raw_token, principal_id, &[])
    }

    /// Seed a known raw token carrying `scopes` for `principal_id`.
    ///
    /// Like [`Self::with_token`], but grants scopes so the seeded token also
    /// satisfies [`ApiTokenStore::verify_scoped`] and the
    /// `#[secured(scopes = [...])]` gate. Hashes via [`hash_api_token`] and
    /// stores through the same path as a minted token.
    #[must_use]
    pub fn with_scoped_token(
        self,
        raw_token: &str,
        principal_id: impl Into<PrincipalId>,
        scopes: &[String],
    ) -> Self {
        self.store_raw_token(
            raw_token,
            &IssueTokenSpec {
                principal_id: &principal_id.into(),
                scopes,
                ..Default::default()
            },
        );
        self
    }

    /// Build a store seeded with the raw token read from environment variable
    /// `var`, registered for `principal_id`.
    ///
    /// The one-liner for a dev / single-tenant MCP server whose bearer token is
    /// supplied out-of-band (an env var) and pasted verbatim into the MCP client
    /// config. Delegates to [`Self::with_token`], so the seeded token verifies
    /// through the same path as a minted one. **Not suitable for production.**
    ///
    /// # Errors
    ///
    /// Returns an error when `var` is unset or holds an empty / whitespace-only
    /// value — a seeding store with no usable token would silently reject every
    /// request, so this fails loudly at startup instead.
    pub fn from_env(var: &str, principal_id: impl Into<PrincipalId>) -> crate::AutumnResult<Self> {
        let raw = std::env::var(var).unwrap_or_default();
        if raw.trim().is_empty() {
            return Err(crate::AutumnError::internal_server_error_msg(format!(
                "InMemoryApiTokenStore::from_env: environment variable `{var}` is unset or empty"
            )));
        }
        Ok(Self::default().with_token(&raw, principal_id))
    }

    /// Insert a freshly-minted token and return its raw value.
    fn insert_token(&self, spec: &IssueTokenSpec<'_>) -> String {
        let raw = generate_raw_token();
        self.store_raw_token(&raw, spec);
        raw
    }

    /// Store `raw_token` for `spec`, hashing it with [`hash_api_token`] into the
    /// same `hash → StoredToken` map that [`Self::resolve_used`] reads.
    ///
    /// Shared by both the random-mint path ([`Self::insert_token`]) and the
    /// seeding builders ([`Self::with_token`] / [`Self::with_scoped_token`]), so
    /// a seeded token flows through the exact same verification path as a minted
    /// one — there is never a second hashing or lookup scheme.
    ///
    /// A blank (empty or whitespace-only) `raw_token` is a **safe no-op**: it is
    /// skipped with a `warn!` rather than stored, so a config typo on the
    /// infallible seeding builders can never mint a `hash("")` credential that a
    /// blank `Authorization: Bearer ` header would then satisfy. This mirrors the
    /// empty/whitespace rejection [`Self::from_env`] applies (which fails loudly
    /// before ever reaching here). Minted tokens ([`Self::insert_token`]) are
    /// never blank, so the guard is a no-op on that path.
    fn store_raw_token(&self, raw_token: &str, spec: &IssueTokenSpec<'_>) {
        if raw_token.trim().is_empty() {
            tracing::warn!(
                "InMemoryApiTokenStore: ignoring a blank (empty or whitespace-only) seed token; \
                 no credential was stored"
            );
            return;
        }
        let hash = hash_api_token(raw_token);
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let stored = StoredToken {
            id,
            principal_id: spec.principal_id.clone(),
            name: spec.name.to_owned(),
            scopes: spec.scopes.to_vec(),
            created_at: self.clock.now(),
            expires_at: spec.expires_at,
            last_used_at: None,
            revoked_at: None,
        };
        self.tokens
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(hash, stored);
    }

    /// Resolve a live token by raw value, stamping `last_used_at`.
    ///
    /// Returns `None` for unknown, revoked, or expired tokens.
    fn resolve_used(&self, raw_token: &str) -> Option<VerifiedToken> {
        let hash = hash_api_token(raw_token);
        let now = self.clock.now();
        let mut guard = self
            .tokens
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stored = guard.get_mut(&hash)?;
        if stored.revoked_at.is_some() || stored.expires_at.is_some_and(|exp| exp <= now) {
            return None;
        }
        stored.last_used_at = Some(now);
        let verified = VerifiedToken {
            principal_id: stored.principal_id.clone(),
            scopes: stored.scopes.clone(),
            name: stored.name.clone(),
            expires_at: stored.expires_at,
        };
        drop(guard);
        Some(verified)
    }
}

impl ApiTokenStore for InMemoryApiTokenStore {
    fn issue<'a>(
        &'a self,
        principal_id: &'a PrincipalId,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<String>> + Send + 'a>> {
        Box::pin(async move {
            Ok(self.insert_token(&IssueTokenSpec {
                principal_id,
                ..Default::default()
            }))
        })
    }

    fn verify<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<PrincipalId>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.resolve_used(raw_token).map(|vt| vt.principal_id)) })
    }

    fn revoke<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<()>> + Send + 'a>> {
        Box::pin(async move {
            let hash = hash_api_token(raw_token);
            let now = self.clock.now();
            let mut guard = self
                .tokens
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(stored) = guard.get_mut(&hash) {
                stored.revoked_at.get_or_insert(now);
            }
            drop(guard);
            Ok(())
        })
    }

    fn issue_scoped<'a>(
        &'a self,
        spec: IssueTokenSpec<'a>,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<String>> + Send + 'a>> {
        Box::pin(async move { Ok(self.insert_token(&spec)) })
    }

    fn verify_scoped<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<VerifiedToken>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.resolve_used(raw_token)) })
    }

    fn list<'a>(
        &'a self,
        principal_id: &'a PrincipalId,
    ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Vec<TokenMetadata>>> + Send + 'a>> {
        Box::pin(async move {
            let mut out: Vec<TokenMetadata> = {
                let guard = self
                    .tokens
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .values()
                    .filter(|s| s.principal_id == *principal_id)
                    .map(|s| TokenMetadata {
                        id: s.id.to_string(),
                        name: s.name.clone(),
                        principal_id: s.principal_id.clone(),
                        scopes: s.scopes.clone(),
                        created_at: s.created_at,
                        expires_at: s.expires_at,
                        last_used_at: s.last_used_at,
                        revoked_at: s.revoked_at,
                    })
                    .collect()
            };
            out.sort_by(|a, b| {
                a.id.parse::<u64>()
                    .unwrap_or(0)
                    .cmp(&b.id.parse().unwrap_or(0))
            });
            Ok(out)
        })
    }
}

/// Issue a new API token for `principal_id` using `store`.
///
/// Returns the raw token string that must be transmitted to the client once.
///
/// # Errors
///
/// Propagates any error from the underlying store.
pub async fn issue_api_token(
    store: &dyn ApiTokenStore,
    principal_id: &PrincipalId,
) -> crate::AutumnResult<String> {
    store.issue(principal_id).await
}

/// Revoke a previously issued API token using `store`.
///
/// After revocation [`RequireApiToken`] rejects requests presenting this token.
///
/// # Errors
///
/// Propagates any error from the underlying store.
pub async fn revoke_api_token(
    store: &dyn ApiTokenStore,
    raw_token: &str,
) -> crate::AutumnResult<()> {
    store.revoke(raw_token).await
}

/// Issue a named, scoped API token with an optional expiry using `store`.
///
/// Returns the raw token string that must be transmitted to the client once.
/// The granted scopes flow into the policy layer when the token authenticates
/// (see [`crate::authorization::PolicyContext::has_scope`] and
/// `#[secured(scopes = [...])]`).
///
/// # Errors
///
/// Propagates any error from the underlying store.
pub async fn issue_scoped_api_token(
    store: &dyn ApiTokenStore,
    spec: IssueTokenSpec<'_>,
) -> crate::AutumnResult<String> {
    store.issue_scoped(spec).await
}

/// List non-secret metadata for every token belonging to `principal_id`.
///
/// The returned [`TokenMetadata`] never includes the raw token or its hash, so
/// it is safe to surface in a management UI or CLI.
///
/// # Errors
///
/// Propagates any error from the underlying store.
pub async fn list_api_tokens(
    store: &dyn ApiTokenStore,
    principal_id: &PrincipalId,
) -> crate::AutumnResult<Vec<TokenMetadata>> {
    store.list(principal_id).await
}

/// Rotate an API token: revoke `raw_token` and mint a replacement carrying the
/// same name and scopes.
///
/// Returns the new raw token, or `None` if `raw_token` was unknown.
///
/// # Errors
///
/// Propagates any error from the underlying store.
pub async fn rotate_api_token(
    store: &dyn ApiTokenStore,
    raw_token: &str,
) -> crate::AutumnResult<Option<String>> {
    store.rotate(raw_token).await
}

/// Private marker inserted into request extensions by [`RequireApiToken`] after
/// a bearer token is successfully verified.
///
/// Crate-visible so the idempotency layer can scope its cache by the verified
/// principal (see `idempotency::bearer_scope_for_parts`). Only
/// [`RequireApiToken`] constructs it, so a client cannot forge one.
#[derive(Clone)]
pub(crate) struct ApiTokenPrincipal(pub(crate) PrincipalId);

/// Scopes granted to the authenticating service token, inserted into request
/// extensions by [`RequireApiToken`] after a bearer token is verified.
///
/// Public so policy code and the `#[secured(scopes = [...])]` gate can read the
/// granted scopes from request extensions. Absent when the request did not
/// authenticate via a scoped token (the empty-scope case).
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
/// use autumn_web::auth::ApiTokenScopes;
/// use autumn_web::reexports::axum::extract::Extension;
///
/// #[get("/whoami")]
/// async fn whoami(scopes: Option<Extension<ApiTokenScopes>>) -> String {
///     match scopes {
///         Some(Extension(ApiTokenScopes(s))) => format!("scopes: {s:?}"),
///         None => "no token scopes".to_owned(),
///     }
/// }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApiTokenScopes(pub Vec<String>);

/// Extractor that yields the verified principal ID from a bearer-protected route.
///
/// The principal ID is inserted by [`RequireApiToken`] after verifying the
/// `Authorization: Bearer <token>` header. Without `RequireApiToken` on the
/// route this extractor returns `401 Unauthorized`.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
/// use autumn_web::auth::ApiToken;
///
/// #[get("/whoami")]
/// async fn whoami(ApiToken(principal): ApiToken) -> String {
///     format!("authenticated as {principal}")
/// }
/// ```
///
/// `Debug` prints `ApiToken(<redacted>)`, so `?token` in a log line does not
/// show the value.
#[derive(Clone)]
pub struct ApiToken(pub PrincipalId);

impl std::fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiToken(<redacted>)")
    }
}

impl<S> FromRequestParts<S> for ApiToken
where
    S: Send + Sync,
{
    type Rejection = AuthRejection;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let principal = parts.extensions.get::<ApiTokenPrincipal>().cloned();
        async move { principal.map(|p| Self(p.0)).ok_or(AuthRejection) }
    }
}

/// Tower [`Layer`](tower::Layer) that validates `Authorization: Bearer <token>`
/// on every inbound request.
///
/// On success the verified principal ID is inserted into request extensions
/// so handlers can retrieve it via the [`ApiToken`] extractor.
/// Requests with a missing, malformed, or revoked token are rejected with
/// `401 Unauthorized` using the same Problem Details contract as
/// [`AuthRejection`].
///
/// Also inserts [`crate::security::RateLimitPrincipal`] so that
/// `key_strategy = "authenticated_principal"` works out of the box.
///
/// Composes with [`RequireAuth`] and session middleware without conflict.
///
/// # Examples
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use autumn_web::auth::{InMemoryApiTokenStore, RequireApiToken};
/// use autumn_web::reexports::axum::{Router, routing::get};
/// use autumn_web::AppState;
///
/// let store = Arc::new(InMemoryApiTokenStore::default());
/// let api_routes = Router::<AppState>::new()
///     .route("/data", get(|| async { "ok" }))
///     .layer(RequireApiToken::new(store));
/// ```
#[derive(Clone)]
pub struct RequireApiToken {
    store: Arc<dyn ApiTokenStore>,
}

impl RequireApiToken {
    /// Create a new [`RequireApiToken`] layer backed by `store`.
    ///
    /// Accepts any `Arc<S>` where `S: ApiTokenStore`, so callers do not need
    /// to explicitly cast to `Arc<dyn ApiTokenStore>`.
    #[must_use]
    pub fn new<S: ApiTokenStore + 'static>(store: Arc<S>) -> Self {
        Self { store }
    }
}

impl<S> tower::Layer<S> for RequireApiToken {
    type Service = RequireApiTokenService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RequireApiTokenService {
            inner,
            store: Arc::clone(&self.store),
        }
    }
}

/// Tower service produced by [`RequireApiToken`].
#[derive(Clone)]
pub struct RequireApiTokenService<S> {
    inner: S,
    store: Arc<dyn ApiTokenStore>,
}

impl<S, ResBody> tower::Service<axum::extract::Request> for RequireApiTokenService<S>
where
    S: tower::Service<axum::extract::Request, Response = Response<ResBody>>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ResBody: From<String> + Default + Send + 'static,
{
    type Response = Response<ResBody>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: axum::extract::Request) -> Self::Future {
        let store = Arc::clone(&self.store);
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);

        Box::pin(async move {
            let raw_token = req
                .headers()
                .get(http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_bearer_token)
                .map(str::to_owned);

            let Some(raw_token) = raw_token else {
                let (request_id, instance) = api_token_problem_context(&req);
                return Ok(api_token_unauthorized_response(request_id, instance));
            };

            match store.verify_scoped(&raw_token).await {
                Ok(Some(verified)) => {
                    let VerifiedToken {
                        principal_id,
                        scopes,
                        ..
                    } = verified;
                    // Lets `key_strategy = "authenticated_principal"` work with no extra layer.
                    req.extensions_mut()
                        .insert(crate::security::RateLimitPrincipal(principal_id.clone()));
                    // Extensions, not the session: the session would persist the scopes onto later
                    // cookie-only requests.
                    req.extensions_mut().insert(ApiTokenScopes(scopes));
                    // Audit actor (#1383). The first resolver wins, so an enclosing
                    // `with_actor(...)` scope is kept.
                    if crate::current::Current::actor().is_none() {
                        crate::current::Current::set_actor(principal_id.clone());
                    }
                    req.extensions_mut().insert(ApiTokenPrincipal(principal_id));
                    inner.call(req).await
                }
                Ok(None) => {
                    let (request_id, instance) = api_token_problem_context(&req);
                    Ok(api_token_unauthorized_response(request_id, instance))
                }
                Err(err) => {
                    let (request_id, instance) = api_token_problem_context(&req);
                    Ok(api_token_error_response(&err, request_id, instance))
                }
            }
        })
    }
}

fn parse_bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("Bearer").then_some(token)
}

/// Build a `401 Unauthorized` response using the standard Problem Details body.
fn api_token_unauthorized_response<ResBody: From<String> + Default>(
    request_id: Option<String>,
    instance: Option<String>,
) -> Response<ResBody> {
    let body = crate::error::problem_details_json_string(
        StatusCode::UNAUTHORIZED,
        "authentication required",
        None,
        None,
        request_id,
        instance,
        true,
    );
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header(http::header::CONTENT_TYPE, "application/problem+json")
        .body(ResBody::from(body))
        .unwrap_or_default()
}

/// Build a Problem Details response from the API token store error.
///
/// Renders through the same classification the canonical [`AutumnError`]
/// response uses: the rendered status/problem type (which carries the
/// explicit problem type and the query-timeout reclassification) and the
/// validation field map. Building the body from `status()` alone derived the
/// wrong `code` and dropped `errors` (issue #2635).
fn api_token_error_response<ResBody: From<String> + Default>(
    err: &crate::AutumnError,
    request_id: Option<String>,
    instance: Option<String>,
) -> Response<ResBody> {
    let (status, problem_type) = err.rendered_problem();
    // `message`, not `Display`: this string becomes the response `detail`,
    // which stays the wrapped error even when the error carries a field map.
    let message = err.message();
    let details = err.details().cloned();
    // Redact server-error detail in the body: a reclassified query timeout reads "Service
    // unavailable", not the store's db message. Filters and logs still get the raw message via
    // `AutumnErrorInfo.message`.
    let body = crate::error::problem_details_json_string(
        status,
        message.clone(),
        details.as_ref(),
        problem_type,
        request_id,
        instance,
        false,
    );
    let mut response = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/problem+json")
        .body(ResBody::from(body))
        .unwrap_or_default();
    response
        .extensions_mut()
        .insert(crate::middleware::AutumnErrorInfo {
            status,
            message,
            details,
            problem_type,
            backtrace_string: None,
        });
    response
}

fn api_token_problem_context(req: &axum::extract::Request) -> (Option<String>, Option<String>) {
    (
        req.extensions()
            .get::<crate::middleware::RequestId>()
            .map(std::string::ToString::to_string),
        Some(req.uri().path().to_owned()),
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// Diesel-backed API Token Store
// ─────────────────────────────────────────────────────────────────────────────

/// Embedded Diesel migrations for the `api_tokens` table.
///
/// Include this in your application's `.migrations()` call so that dev/test
/// startup migration checks can create and validate the `api_tokens` table
/// alongside your own migrations. In production, `autumn migrate` applies the
/// matching framework migration before token commands or `DbApiTokenStore`
/// need the table:
///
/// ```rust,ignore
/// use autumn_web::auth::API_TOKEN_MIGRATIONS;
///
/// #[autumn_web::main]
/// async fn main() {
///     autumn_web::app()
///         .migrations(API_TOKEN_MIGRATIONS)
///         .run()
///         .await;
/// }
/// ```
#[cfg(feature = "db")]
pub const API_TOKEN_MIGRATIONS: diesel_migrations::EmbeddedMigrations =
    diesel_migrations::embed_migrations!("migrations");

// The store is typed on `AsyncPgConnection`, so it needs the Postgres client.
#[cfg(feature = "postgres")]
mod db_store {
    use std::future::Future;
    use std::pin::Pin;

    use std::sync::Arc;

    use diesel::OptionalExtension as _;
    use diesel::prelude::*;
    use diesel_async::AsyncPgConnection;
    use diesel_async::RunQueryDsl;
    use diesel_async::pooled_connection::deadpool::Pool;

    use super::{
        ApiTokenStore, IssueTokenSpec, PrincipalId, TokenMetadata, VerifiedToken,
        generate_raw_token, hash_api_token, scopes_from_json,
    };
    use crate::db::SqlDateTime;
    use crate::error::AutumnError;
    use crate::time::{ClockSource, SignedDuration, SystemClock, Timestamp, civil, tz};

    diesel::table! {
        api_tokens (id) {
            id -> Int8,
            token_hash -> Text,
            principal_id -> Text,
            created_at -> Timestamp,
            revoked_at -> Nullable<Timestamp>,
            name -> Text,
            scopes -> Jsonb,
            expires_at -> Nullable<Timestamp>,
            last_used_at -> Nullable<Timestamp>,
        }
    }

    #[derive(Insertable)]
    #[diesel(table_name = api_tokens)]
    struct NewApiToken<'a> {
        token_hash: &'a str,
        principal_id: &'a PrincipalId,
        name: &'a str,
        scopes: serde_json::Value,
        expires_at: Option<SqlDateTime>,
    }

    /// Row shape returned by [`DbApiTokenStore::list`].
    #[derive(Queryable)]
    struct TokenRow {
        id: i64,
        name: String,
        principal_id: PrincipalId,
        scopes: serde_json::Value,
        created_at: SqlDateTime,
        expires_at: Option<SqlDateTime>,
        last_used_at: Option<SqlDateTime>,
        revoked_at: Option<SqlDateTime>,
    }

    /// The UTC wall-clock value the `TIMESTAMP` columns store for `ts`.
    fn to_column(ts: Timestamp) -> SqlDateTime {
        SqlDateTime(tz::Offset::UTC.to_datetime(ts))
    }

    /// A stored UTC wall-clock value as an instant. A value past either end
    /// of [`Timestamp`]'s range saturates to [`Timestamp::MAX`] /
    /// [`Timestamp::MIN`].
    fn to_utc(value: SqlDateTime) -> Timestamp {
        let dt: civil::DateTime = value.0;
        tz::Offset::UTC.to_timestamp(dt).unwrap_or_else(|_| {
            if dt.year() < 0 {
                Timestamp::MIN
            } else {
                Timestamp::MAX
            }
        })
    }

    fn scopes_to_json(scopes: &[String]) -> serde_json::Value {
        serde_json::Value::Array(
            scopes
                .iter()
                .map(|s| serde_json::Value::String(s.clone()))
                .collect(),
        )
    }

    /// Postgres-backed [`ApiTokenStore`].
    ///
    /// Tokens are hashed at rest (SHA-256) and never stored in plaintext.
    /// Suitable for production deployments where token state must survive
    /// process restarts and be shared across instances.
    ///
    /// Carries name, scopes, optional expiry, and `last_used_at` in the managed
    /// `api_tokens` table (see [`super::API_TOKEN_MIGRATIONS`]). Expired tokens
    /// fail to verify; `last_used_at` is stamped on every successful use.
    ///
    /// # Setup
    ///
    /// Pass [`super::API_TOKEN_MIGRATIONS`] to your app builder so dev/test
    /// startup migration checks can create and validate the `api_tokens`
    /// table automatically. In production, run `autumn migrate`; the CLI
    /// applies the matching framework migration explicitly.
    ///
    /// ```rust,ignore
    /// use autumn_web::auth::{API_TOKEN_MIGRATIONS, DbApiTokenStore};
    /// use autumn_web::db::Pool;
    ///
    /// let store = DbApiTokenStore::new(pool.clone());
    /// autumn_web::app()
    ///     .migrations(API_TOKEN_MIGRATIONS)
    ///     .run()
    ///     .await;
    /// ```
    #[derive(Clone)]
    pub struct DbApiTokenStore {
        pool: Pool<AsyncPgConnection>,
        clock: Arc<dyn ClockSource>,
    }

    impl DbApiTokenStore {
        /// Create a [`DbApiTokenStore`] backed by `pool`.
        #[must_use]
        pub fn new(pool: Pool<AsyncPgConnection>) -> Self {
            Self {
                pool,
                clock: Arc::new(SystemClock),
            }
        }

        /// Replace the clock used to evaluate expiry and stamp `last_used_at`.
        ///
        /// Defaults to [`SystemClock`]; tests pass a fixed/ticking clock to make
        /// expiry and usage timestamps deterministic.
        #[must_use]
        pub fn with_clock(mut self, clock: Arc<dyn ClockSource>) -> Self {
            self.clock = clock;
            self
        }

        async fn conn(
            &self,
        ) -> crate::AutumnResult<diesel_async::pooled_connection::deadpool::Object<AsyncPgConnection>>
        {
            self.pool
                .get()
                .await
                .map_err(|e| AutumnError::internal_server_error_msg(e.to_string()))
        }
    }

    impl ApiTokenStore for DbApiTokenStore {
        fn issue<'a>(
            &'a self,
            principal_id: &'a PrincipalId,
        ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<String>> + Send + 'a>> {
            self.issue_scoped(IssueTokenSpec {
                principal_id,
                ..Default::default()
            })
        }

        fn verify<'a>(
            &'a self,
            raw_token: &'a str,
        ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<PrincipalId>>> + Send + 'a>>
        {
            Box::pin(async move {
                Ok(self
                    .verify_scoped(raw_token)
                    .await?
                    .map(|vt| vt.principal_id))
            })
        }

        fn revoke<'a>(
            &'a self,
            raw_token: &'a str,
        ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<()>> + Send + 'a>> {
            Box::pin(async move {
                let hash = hash_api_token(raw_token);
                let now = to_column(self.clock.now());
                let mut conn = self.conn().await?;
                diesel::update(api_tokens::table)
                    .filter(api_tokens::token_hash.eq(&hash))
                    .filter(api_tokens::revoked_at.is_null())
                    .set(api_tokens::revoked_at.eq(Some(now)))
                    .execute(&mut conn)
                    .await
                    .map_err(|e| AutumnError::internal_server_error_msg(e.to_string()))?;
                Ok(())
            })
        }

        fn issue_scoped<'a>(
            &'a self,
            spec: IssueTokenSpec<'a>,
        ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<String>> + Send + 'a>> {
            Box::pin(async move {
                let raw = generate_raw_token();
                let hash = hash_api_token(&raw);
                let mut conn = self.conn().await?;
                diesel::insert_into(api_tokens::table)
                    .values(NewApiToken {
                        token_hash: &hash,
                        principal_id: spec.principal_id,
                        name: spec.name,
                        scopes: scopes_to_json(spec.scopes),
                        expires_at: spec.expires_at.map(to_column),
                    })
                    .execute(&mut conn)
                    .await
                    .map_err(|e| AutumnError::internal_server_error_msg(e.to_string()))?;
                Ok(raw)
            })
        }

        fn rotate<'a>(
            &'a self,
            raw_token: &'a str,
        ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<String>>> + Send + 'a>>
        {
            Box::pin(async move {
                #[derive(diesel::QueryableByName)]
                struct CountRow {
                    #[diesel(sql_type = diesel::sql_types::BigInt)]
                    count: i64,
                }

                let old_hash = hash_api_token(raw_token);
                let new_raw = generate_raw_token();
                let new_hash = hash_api_token(&new_raw);
                let now = to_column(self.clock.now());
                let mut conn = self.conn().await?;
                // One statement, so revoke and replace are atomic. An unknown or revoked old hash
                // updates no rows, inserts nothing and counts 0 (None). $3 is the store clock's
                // `now`, the same instant `verify_scoped` checks expiry against.
                let row: CountRow = diesel::sql_query(
                    "WITH rotated AS ( \
                        UPDATE api_tokens \
                        SET revoked_at = $3 \
                        WHERE token_hash = $1 AND revoked_at IS NULL \
                            AND (expires_at IS NULL OR expires_at > $3) \
                        RETURNING principal_id, name, scopes, expires_at \
                     ), \
                     inserted AS ( \
                        INSERT INTO api_tokens (token_hash, principal_id, name, scopes, expires_at) \
                        SELECT $2, principal_id, name, scopes, expires_at FROM rotated \
                        RETURNING 1 \
                     ) \
                     SELECT COUNT(*)::bigint AS count FROM inserted",
                )
                .bind::<diesel::sql_types::Text, _>(&old_hash)
                .bind::<diesel::sql_types::Text, _>(&new_hash)
                .bind::<diesel::sql_types::Timestamp, _>(now)
                .get_result(&mut conn)
                .await
                .map_err(|e| AutumnError::internal_server_error_msg(e.to_string()))?;
                if row.count == 0 {
                    Ok(None)
                } else {
                    Ok(Some(new_raw))
                }
            })
        }

        fn verify_scoped<'a>(
            &'a self,
            raw_token: &'a str,
        ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Option<VerifiedToken>>> + Send + 'a>>
        {
            Box::pin(async move {
                let hash = hash_api_token(raw_token);
                let now = to_column(self.clock.now());
                let mut conn = self.conn().await?;
                // Live tokens only: not revoked, and either no expiry or not yet expired.
                #[allow(clippy::type_complexity)]
                let row: Option<(
                    i64,
                    PrincipalId,
                    String,
                    Option<SqlDateTime>,
                    serde_json::Value,
                    Option<SqlDateTime>,
                )> = api_tokens::table
                    .filter(api_tokens::token_hash.eq(&hash))
                    .filter(api_tokens::revoked_at.is_null())
                    .filter(
                        api_tokens::expires_at
                            .is_null()
                            .or(api_tokens::expires_at.gt(now)),
                    )
                    .select((
                        api_tokens::id,
                        api_tokens::principal_id,
                        api_tokens::name,
                        api_tokens::expires_at,
                        api_tokens::scopes,
                        api_tokens::last_used_at,
                    ))
                    .first(&mut conn)
                    .await
                    .optional()
                    .map_err(|e| AutumnError::internal_server_error_msg(e.to_string()))?;

                let Some((id, principal_id, name, expires_at_naive, scopes_json, last_used_at)) =
                    row
                else {
                    return Ok(None);
                };
                // Stamp `last_used_at` at most every 5 minutes, not on every request.
                let threshold = SqlDateTime(
                    now.0
                        .checked_sub(SignedDuration::from_mins(5))
                        .unwrap_or(civil::DateTime::MIN),
                );
                // The stamp only moves forward, so a recent stamp read above is still recent:
                // the `UPDATE` below would match no row. Skip the round trip.
                if last_used_at.is_none_or(|used| used.0 < threshold.0) {
                    let _ = diesel::update(
                        api_tokens::table.filter(api_tokens::id.eq(id)).filter(
                            api_tokens::last_used_at
                                .is_null()
                                .or(api_tokens::last_used_at.lt(threshold)),
                        ),
                    )
                    .set(api_tokens::last_used_at.eq(Some(now)))
                    .execute(&mut conn)
                    .await;
                }
                Ok(Some(VerifiedToken {
                    principal_id,
                    scopes: scopes_from_json(&scopes_json),
                    name,
                    expires_at: expires_at_naive.map(to_utc),
                }))
            })
        }

        fn list<'a>(
            &'a self,
            principal_id: &'a PrincipalId,
        ) -> Pin<Box<dyn Future<Output = crate::AutumnResult<Vec<TokenMetadata>>> + Send + 'a>>
        {
            Box::pin(async move {
                let mut conn = self.conn().await?;
                let rows: Vec<TokenRow> = api_tokens::table
                    .filter(api_tokens::principal_id.eq(principal_id))
                    .order(api_tokens::id.asc())
                    .select((
                        api_tokens::id,
                        api_tokens::name,
                        api_tokens::principal_id,
                        api_tokens::scopes,
                        api_tokens::created_at,
                        api_tokens::expires_at,
                        api_tokens::last_used_at,
                        api_tokens::revoked_at,
                    ))
                    .load(&mut conn)
                    .await
                    .map_err(|e| AutumnError::internal_server_error_msg(e.to_string()))?;
                Ok(rows
                    .into_iter()
                    .map(|r| TokenMetadata {
                        id: r.id.to_string(),
                        name: r.name,
                        principal_id: r.principal_id,
                        scopes: scopes_from_json(&r.scopes),
                        created_at: to_utc(r.created_at),
                        expires_at: r.expires_at.map(to_utc),
                        last_used_at: r.last_used_at.map(to_utc),
                        revoked_at: r.revoked_at.map(to_utc),
                    })
                    .collect())
            })
        }
    }
}

#[cfg(feature = "postgres")]
pub use db_store::DbApiTokenStore;
/// Convert a JSONB `serde_json::Value` (array of strings) to a flat scope list.
///
/// Returns an empty `Vec` for non-array values; non-string array elements are
/// silently skipped. This is the canonical deserializer for the `scopes` JSONB
/// column shared by `DbApiTokenStore` and the admin panel.
#[cfg(feature = "db")]
#[doc(hidden)]
#[must_use]
pub fn scopes_from_json(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal `AppState` for middleware tests, parameterized only by
    /// the auth session key (the sole field these tests vary). Collapses the
    /// otherwise-identical struct literal that each test would copy verbatim.
    fn test_app_state(auth_session_key: &str) -> crate::state::AppState {
        crate::state::AppState::from_inner(crate::state::AppStateInner {
            auth_session_key: auth_session_key.into(),
            ..crate::state::AppStateInner::test_default_fields()
        })
    }

    #[tokio::test]
    async fn hash_and_verify_password() {
        let hash = hash_password("test_password").await.unwrap();
        assert!(hash.expose_secret().starts_with("$2b$"));
        assert!(verify_password("test_password", &hash).await.unwrap());
        assert!(!verify_password("wrong_password", &hash).await.unwrap());
    }

    #[tokio::test]
    async fn verify_invalid_hash_returns_false() {
        let result = verify_password("test", &PasswordDigest::new("not-a-valid-hash")).await;
        assert!(result.is_ok());
        assert!(!result.unwrap());
    }

    #[tokio::test]
    async fn verify_password_rejects_invalid_hash_format_safely() {
        let result = verify_password("test", &PasswordDigest::new("short")).await;
        assert!(result.is_ok());
        assert!(!result.unwrap());

        let bad_prefix = "a".repeat(60);
        let result = verify_password("test", &PasswordDigest::new(bad_prefix)).await;
        assert!(result.is_ok());
        assert!(!result.unwrap());

        let bad_length = "$2b$12$short";
        let result = verify_password("test", &PasswordDigest::new(bad_length)).await;
        assert!(result.is_ok());
        assert!(!result.unwrap());
    }

    #[test]
    fn auth_config_defaults() {
        let config = AuthConfig::default();
        assert_eq!(config.bcrypt_cost, 12);
        assert_eq!(config.session_key, "user_id");
        #[cfg(feature = "oauth2")]
        assert!(config.oauth2.providers.is_empty());
    }

    /// Issue #819 — credential-changing events revoke other sessions by
    /// default, and `last_seen_at` writes are throttled to one per minute.
    #[test]
    fn session_tracking_config_defaults_to_revoke_on_credential_change() {
        let config = AuthConfig::default();
        assert!(config.sessions.revoke_on_credential_change);
        assert_eq!(config.sessions.last_seen_update_secs, 60);
    }

    /// `[auth.sessions]` can be disabled / tuned from `autumn.toml`.
    #[test]
    fn session_tracking_config_deserializes_from_toml() {
        let cfg: crate::config::AutumnConfig = toml::from_str(
            r"
            [auth.sessions]
            revoke_on_credential_change = false
            last_seen_update_secs = 5
            ",
        )
        .expect("config must parse");
        assert!(!cfg.auth.sessions.revoke_on_credential_change);
        assert_eq!(cfg.auth.sessions.last_seen_update_secs, 5);
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn oauth2_config_deserializes_provider_tables() {
        let cfg: crate::config::AutumnConfig = toml::from_str(
            r#"
            [auth.oauth2.github]
            client_id = "cid"
            client_secret = "secret"
            authorize_url = "https://github.com/login/oauth/authorize"
            token_url = "https://github.com/login/oauth/access_token"
            redirect_uri = "http://localhost:3000/auth/github/callback"
            "#,
        )
        .unwrap();
        let provider = cfg.auth.oauth2.providers.get("github").unwrap();
        assert_eq!(provider.client_id, "cid");
        assert_eq!(provider.scope, "");
        assert!(provider.issuer.is_none());
        assert!(provider.jwks_url.is_none());
    }

    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn oauth2_authorize_url_sets_state_and_nonce() {
        let session = crate::session::Session::new_for_test("s1".into(), HashMap::new());
        let provider = OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: "https://idp.example/authorize".into(),
            token_url: "https://idp.example/token".into(),
            userinfo_url: None,
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: "openid profile".into(),
            issuer: None,
            jwks_url: None,
            discovery_url: None,
        };
        let url = oauth2_authorize_url(&session, "github", &provider)
            .await
            .unwrap();
        assert!(url.contains("response_type=code"));
        assert!(session.get("oauth2:github:state").await.is_some());
        assert!(session.get("oauth2:github:nonce").await.is_some());
    }

    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn oauth2_authorize_url_omits_scope_when_empty() {
        let session = crate::session::Session::new_for_test("s1".into(), HashMap::new());
        let provider = OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: "https://idp.example/authorize".into(),
            token_url: "https://idp.example/token".into(),
            userinfo_url: None,
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: String::new(),
            issuer: None,
            jwks_url: None,
            discovery_url: None,
        };
        let url = oauth2_authorize_url(&session, "github", &provider)
            .await
            .unwrap();
        assert!(!url.contains("scope="));
    }

    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn validate_id_token_requires_oidc_metadata() {
        let provider = OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: "https://idp.example/authorize".into(),
            token_url: "https://idp.example/token".into(),
            userinfo_url: None,
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: "openid profile".into(),
            issuer: None,
            jwks_url: None,
            discovery_url: None,
        };
        let err = validate_and_decode_id_token("bad.token.value", &provider)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "provider.issuer required for oidc");
    }

    /// RFC 7515 appendix A.2 example RSA public key as a JWK, optionally with
    /// a declared `alg`.
    #[cfg(feature = "oauth2")]
    fn rsa_test_jwk_json(key_algorithm: Option<&str>) -> serde_json::Value {
        let mut jwk = serde_json::json!({
            "kty": "RSA",
            "kid": "test-kid",
            "n": "ofgWCuLjybRlzo0tZWJjNiuSfb4p4fAkd_wWJcyQoTbji9k0l8W26mPddxHmfHQp\
                  -Vaw-4qPCJrcS2mJPMEzP1Pt0Bm4d4QlL-yRT-SFd2lZS-pCgNMsD1W_YpRPEwOW\
                  vG6b32690r2jZ47soMZo9wGzjb_7OMg0LOL-bSf63kpaSHSXndS5z5rexMdbBYUs\
                  LA9e-KXBdQOS-UTo7WTBEMa2R2CapHg665xsmtdVMTBQY4uDZlxvb3qCo5ZwKh9k\
                  G4LT6_I5IhlJH7aGhyxXFvUK-DWNmoudF8NAco9_h9iaGNj8q2ethFkMLs91kzk2\
                  PAcDTW9gb54h4FRWyuXpoQ",
            "e": "AQAB"
        });
        if let Some(alg) = key_algorithm {
            jwk["alg"] = serde_json::json!(alg);
        }
        jwk
    }

    /// A JWKS entry with a `kty` this crate does not know (jsonwebtoken's
    /// `AlgorithmParameters::Other`) must be rejected, not mapped to a
    /// signature algorithm.
    #[cfg(feature = "oauth2")]
    #[test]
    fn unknown_jwk_key_type_is_rejected() {
        let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(serde_json::json!({
            "kty": "AKP",
            "kid": "post-quantum-1",
            "pub": "AAAA"
        }))
        .expect("unknown kty deserializes into AlgorithmParameters::Other");
        let err = jwk_allowed_algorithms(&jwk).expect_err("unknown key type must be refused");
        assert_eq!(
            err.status(),
            crate::reexports::http::StatusCode::UNAUTHORIZED
        );
    }

    #[cfg(feature = "oauth2")]
    fn rsa_test_jwk(key_algorithm: Option<&str>) -> jsonwebtoken::jwk::Jwk {
        serde_json::from_value(rsa_test_jwk_json(key_algorithm)).unwrap()
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn jwk_allowed_algorithms_pins_declared_algorithm() {
        let algs = jwk_allowed_algorithms(&rsa_test_jwk(Some("RS256"))).unwrap();
        assert_eq!(algs, vec![jsonwebtoken::Algorithm::RS256]);
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn jwk_allowed_algorithms_rejects_symmetric_declared_algorithm() {
        let err = jwk_allowed_algorithms(&rsa_test_jwk(Some("HS256"))).unwrap_err();
        assert!(
            err.to_string().contains("not allowed"),
            "expected symmetric alg rejection, got: {err}"
        );
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn jwk_allowed_algorithms_derives_asymmetric_set_from_key_type() {
        let algs = jwk_allowed_algorithms(&rsa_test_jwk(None)).unwrap();
        assert!(algs.contains(&jsonwebtoken::Algorithm::RS256));
        assert!(algs.contains(&jsonwebtoken::Algorithm::PS256));
        assert!(!algs.contains(&jsonwebtoken::Algorithm::HS256));
        assert!(!algs.contains(&jsonwebtoken::Algorithm::HS384));
        assert!(!algs.contains(&jsonwebtoken::Algorithm::HS512));
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn jwk_allowed_algorithms_rejects_symmetric_octet_key() {
        let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(serde_json::json!({
            "kty": "oct",
            "kid": "sym-kid",
            "k": "c2VjcmV0"
        }))
        .unwrap();
        let err = jwk_allowed_algorithms(&jwk).unwrap_err();
        assert!(
            err.to_string().contains("symmetric jwk not allowed"),
            "expected symmetric jwk rejection, got: {err}"
        );
    }

    /// Serves a fixed JSON body over plain HTTP/1.1 on a random localhost
    /// port; returns the URL to fetch it from.
    #[cfg(feature = "oauth2")]
    async fn spawn_jwks_stub(body: String) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        format!("http://{addr}/jwks")
    }

    #[cfg(feature = "oauth2")]
    fn oidc_test_provider(jwks_url: String) -> OAuth2ProviderConfig {
        OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: "https://idp.example/authorize".into(),
            token_url: "https://idp.example/token".into(),
            userinfo_url: None,
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: "openid".into(),
            issuer: Some("https://idp.example".into()),
            jwks_url: Some(jwks_url),
            discovery_url: None,
        }
    }

    #[cfg(feature = "oauth2")]
    fn unix_now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// Algorithm-confusion attack: the JWKS serves an RSA public key, and the
    /// attacker forges an HS256 token (HMAC keyed with material derivable
    /// from the public key). The token must be rejected because its header
    /// alg is not in the set pinned from the JWK — before any signature
    /// check is even attempted.
    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn validate_id_token_rejects_hs256_against_rsa_jwks_key() {
        let jwks_body = serde_json::json!({ "keys": [rsa_test_jwk_json(None)] }).to_string();
        let provider = oidc_test_provider(spawn_jwks_stub(jwks_body).await);

        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
        header.kid = Some("test-kid".into());
        let claims = serde_json::json!({
            "sub": "attacker-controlled",
            "iss": "https://idp.example",
            "aud": "cid",
            "exp": unix_now_secs() + 3600,
        });
        let token = jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(b"guessed-public-key-material")
                .expect("non-empty HMAC key"),
        )
        .unwrap();

        let err = validate_and_decode_id_token(&token, &provider)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("not permitted by matching jwk"),
            "expected algorithm pinning rejection, got: {err}"
        );
    }

    /// A token whose header declares `alg: none` must be rejected outright.
    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn validate_id_token_rejects_alg_none() {
        use base64::Engine as _;
        let b64 = |v: &serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
        };
        let header = b64(&serde_json::json!({"alg": "none", "kid": "test-kid", "typ": "JWT"}));
        let payload = b64(&serde_json::json!({
            "sub": "attacker-controlled",
            "iss": "https://idp.example",
            "aud": "cid",
            "exp": unix_now_secs() + 3600,
        }));
        let token = format!("{header}.{payload}.");

        // Unreachable jwks_url: the token must be rejected before any fetch.
        let provider = oidc_test_provider("http://127.0.0.1:9/jwks".into());
        let err = validate_and_decode_id_token(&token, &provider)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("invalid id_token header"),
            "expected header rejection for alg=none, got: {err}"
        );
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn parse_oauth2_token_response_supports_form_encoded_payload() {
        let token = parse_oauth2_token_response(
            Some("application/x-www-form-urlencoded"),
            "access_token=abc123&token_type=bearer&id_token=xyz789&extra_field=ignored",
        )
        .unwrap();
        assert_eq!(token.access_token, "abc123");
        assert_eq!(token.token_type.as_deref(), Some("bearer"));
        assert_eq!(token.id_token.as_deref(), Some("xyz789"));
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn parse_oauth2_token_response_fails_without_access_token() {
        let err = parse_oauth2_token_response(
            Some("application/x-www-form-urlencoded"),
            "token_type=bearer&id_token=xyz789",
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "token response missing access_token");
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn extract_subject_allows_userinfo_id_fallback() {
        let claims = serde_json::json!({ "id": 42 });
        let subject = extract_subject(&claims, IdentitySource::UserInfo).unwrap();
        assert_eq!(subject, "42");
    }

    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn validate_callback_state_preserves_state_on_mismatch() {
        let session = crate::session::Session::new_for_test("s1".into(), HashMap::new());
        session
            .insert("oauth2:github:state".to_owned(), "real-state".to_owned())
            .await;
        let bad_callback = OAuth2Callback {
            code: "c".into(),
            state: "wrong-state".into(),
        };
        let err = validate_callback_state(&session, "github", &bad_callback)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("state mismatch"));
        assert_eq!(
            session.get("oauth2:github:state").await.as_deref(),
            Some("real-state")
        );
    }

    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn validate_oidc_nonce_rejects_missing_nonce_for_id_token() {
        let session = crate::session::Session::new_for_test("s1".into(), HashMap::new());
        // No nonce stored.
        let claims = serde_json::json!({ "nonce": "any" });
        let err = validate_oidc_nonce(&session, "github", &claims, IdentitySource::IdToken)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("nonce missing from session"));
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn extract_subject_requires_sub_for_id_token() {
        let claims = serde_json::json!({ "id": "abc" });
        let err = extract_subject(&claims, IdentitySource::IdToken).unwrap_err();
        assert_eq!(err.to_string(), "missing sub claim");
    }

    #[test]
    fn auth_rejection_is_401() {
        let rejection = AuthRejection;
        let response = rejection.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn auth_rejection_display() {
        assert_eq!(AuthRejection.to_string(), "authentication required");
    }

    #[tokio::test]
    async fn auth_extractor_returns_401_when_no_user() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use tower::ServiceExt;

        #[derive(Clone)]
        struct TestUser {
            name: String,
        }

        async fn handler(Auth(user): Auth<TestUser>) -> String {
            user.name
        }

        let state = test_app_state("user_id");

        let app = Router::new().route("/", get(handler)).with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn auth_extractor_returns_user_when_present() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use tower::ServiceExt;

        #[derive(Clone)]
        struct TestUser {
            name: String,
        }

        async fn handler(Auth(user): Auth<TestUser>) -> String {
            user.name
        }

        let state = test_app_state("user_id");

        // Middleware that inserts a user into extensions
        let app = Router::new()
            .route("/", get(handler))
            .layer(axum::middleware::from_fn(
                |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                    req.extensions_mut().insert(TestUser {
                        name: "alice".into(),
                    });
                    next.run(req).await
                },
            ))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "alice");
    }

    #[tokio::test]
    async fn require_auth_rejects_unauthenticated() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer};

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/protected", get(|| async { "secret" }))
            .layer(RequireAuth::new("user_id"))
            .layer(SessionLayer::new(
                MemoryStore::new(),
                SessionConfig::default(),
            ))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/protected")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    // ── __check_secured tests ────────────────────────────────

    #[tokio::test]
    async fn check_secured_rejects_unauthenticated() {
        let session =
            crate::session::Session::new_for_test(String::new(), std::collections::HashMap::new());
        let result = __check_secured(&session, &[]).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(err.to_string(), "authentication required");
    }

    #[tokio::test]
    async fn check_secured_allows_authenticated() {
        let data = std::collections::HashMap::from([("user_id".into(), "42".into())]);
        let session = crate::session::Session::new_for_test("sess".into(), data);
        let result = __check_secured(&session, &[]).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn check_secured_rejects_wrong_role() {
        let data = std::collections::HashMap::from([
            ("user_id".into(), "42".into()),
            ("role".into(), "viewer".into()),
        ]);
        let session = crate::session::Session::new_for_test("sess".into(), data);
        let result = __check_secured(&session, &["admin"]).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert_eq!(err.to_string(), "insufficient permissions");
    }

    #[tokio::test]
    async fn check_secured_allows_matching_role() {
        let data = std::collections::HashMap::from([
            ("user_id".into(), "42".into()),
            ("role".into(), "admin".into()),
        ]);
        let session = crate::session::Session::new_for_test("sess".into(), data);
        let result = __check_secured(&session, &["admin"]).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn check_secured_allows_any_of_multiple_roles() {
        let data = std::collections::HashMap::from([
            ("user_id".into(), "42".into()),
            ("role".into(), "editor".into()),
        ]);
        let session = crate::session::Session::new_for_test("sess".into(), data);
        let result = __check_secured(&session, &["admin", "editor"]).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn check_secured_seeds_actor_when_none_established() {
        crate::current::scope_request(async {
            assert_eq!(crate::current::Current::actor(), None);
            let data = std::collections::HashMap::from([("user_id".into(), "42".into())]);
            let session = crate::session::Session::new_for_test("sess".into(), data);
            let result = __check_secured_with_key(&session, "user_id", &[]).await;
            assert!(result.is_ok());
            assert_eq!(crate::current::Current::actor(), Some("42".into()));
        })
        .await;
    }

    #[tokio::test]
    async fn check_secured_preserves_already_established_actor() {
        // A `RequireApiToken` route with `#[secured]` and a session cookie: the outer bearer
        // layer set the actor first, and the session user must not overwrite it (#1383).
        crate::current::scope_request(async {
            crate::current::Current::set_actor("token-principal".to_owned());
            let data = std::collections::HashMap::from([("user_id".into(), "42".into())]);
            let session = crate::session::Session::new_for_test("sess".into(), data);
            let result = __check_secured_with_key(&session, "user_id", &[]).await;
            assert!(result.is_ok());
            assert_eq!(
                crate::current::Current::actor(),
                Some("token-principal".into())
            );
        })
        .await;
    }

    // ── #[secured] macro integration tests ──────────────────────

    #[tokio::test]
    async fn secured_macro_rejects_unauthenticated() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer};

        #[autumn_macros::secured]
        async fn protected_handler() -> crate::AutumnResult<&'static str> {
            Ok("secret")
        }

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/", get(protected_handler))
            .layer(SessionLayer::new(
                MemoryStore::new(),
                SessionConfig::default(),
            ))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn secured_macro_allows_authenticated() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use http::header::COOKIE;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        #[autumn_macros::secured]
        async fn protected_handler() -> crate::AutumnResult<&'static str> {
            Ok("secret")
        }

        let store = MemoryStore::new();
        store
            .save(
                &"sess1".into(),
                std::collections::HashMap::from([("user_id".into(), "42".into())]),
            )
            .await
            .unwrap();

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/", get(protected_handler))
            .layer(SessionLayer::new(store, SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(COOKIE, "autumn.sid=sess1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "secret");
    }

    #[tokio::test]
    async fn secured_macro_honors_configured_auth_session_key() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use http::header::COOKIE;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        #[autumn_macros::secured]
        async fn account_handler() -> crate::AutumnResult<&'static str> {
            Ok("account")
        }

        let store = MemoryStore::new();
        store
            .save(
                &"sess1".into(),
                std::collections::HashMap::from([
                    ("uid".into(), "42".into()),
                    ("account_id".into(), "42".into()),
                ]),
            )
            .await
            .unwrap();

        let state = test_app_state("uid");

        let app = Router::new()
            .route("/account", get(account_handler))
            .layer(SessionLayer::new(store, SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/account")
                    .header(COOKIE, "autumn.sid=sess1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "account");
    }

    #[tokio::test]
    async fn secured_macro_with_role_rejects_wrong_role() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use http::header::COOKIE;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        #[autumn_macros::secured("admin")]
        async fn admin_only() -> crate::AutumnResult<&'static str> {
            Ok("admin area")
        }

        let store = MemoryStore::new();
        store
            .save(
                &"sess1".into(),
                std::collections::HashMap::from([
                    ("user_id".into(), "42".into()),
                    ("role".into(), "viewer".into()),
                ]),
            )
            .await
            .unwrap();

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/", get(admin_only))
            .layer(SessionLayer::new(store, SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(COOKIE, "autumn.sid=sess1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn secured_macro_with_multiple_roles_allows_match() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use http::header::COOKIE;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        #[autumn_macros::secured("admin", "editor")]
        async fn content_handler() -> crate::AutumnResult<&'static str> {
            Ok("content")
        }

        let store = MemoryStore::new();
        store
            .save(
                &"sess1".into(),
                std::collections::HashMap::from([
                    ("user_id".into(), "42".into()),
                    ("role".into(), "editor".into()),
                ]),
            )
            .await
            .unwrap();

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/", get(content_handler))
            .layer(SessionLayer::new(store, SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(COOKIE, "autumn.sid=sess1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "content");
    }

    #[tokio::test]
    async fn require_auth_allows_authenticated() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use http::header::COOKIE;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        let store = MemoryStore::new();
        let mut session_data = std::collections::HashMap::new();
        session_data.insert("user_id".into(), "42".into());
        store
            .save(&"valid-session".into(), session_data)
            .await
            .unwrap();

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/protected", get(|| async { "secret" }))
            .layer(RequireAuth::new("user_id"))
            .layer(SessionLayer::new(store, SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/protected")
                    .header(COOKIE, "autumn.sid=valid-session")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "secret");
    }

    #[tokio::test]
    async fn require_auth_sets_rate_limit_principal() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use http::header::COOKIE;
        use tower::ServiceExt;

        use crate::security::RateLimitPrincipal;
        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        async fn handler(
            axum::Extension(principal): axum::Extension<RateLimitPrincipal>,
        ) -> String {
            principal.0.into_string()
        }

        let store = MemoryStore::new();
        let mut session_data = std::collections::HashMap::new();
        session_data.insert("user_id".into(), "42".into());
        store
            .save(&"valid-session".into(), session_data)
            .await
            .unwrap();

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/protected", get(handler))
            .layer(RequireAuth::new("user_id"))
            .layer(SessionLayer::new(store, SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/protected")
                    .header(COOKIE, "autumn.sid=valid-session")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "42");
    }

    #[tokio::test]
    async fn require_auth_rate_limits_by_session_principal() {
        // RequireAuth (outer) sets RateLimitPrincipal, so the inner RateLimitLayer keys on the
        // principal, not the IP.
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use http::header::COOKIE;
        use tower::ServiceExt;

        use crate::security::{KeyStrategy, RateLimitConfig, RateLimitLayer};
        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        let session_store = MemoryStore::new();
        let mut data_a = std::collections::HashMap::new();
        data_a.insert("user_id".into(), "user-1".into());
        session_store.save(&"sess-a".into(), data_a).await.unwrap();
        let mut data_b = std::collections::HashMap::new();
        data_b.insert("user_id".into(), "user-2".into());
        session_store.save(&"sess-b".into(), data_b).await.unwrap();

        let rl_config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 1,
            key_strategy: KeyStrategy::AuthenticatedPrincipal,
            ..Default::default()
        };

        let state = test_app_state("user_id");

        let app = Router::new()
            .route("/protected", get(|| async { "ok" }))
            .layer(RateLimitLayer::from_config(&rl_config)) // inner — reads principal
            .layer(RequireAuth::new("user_id")) // outer — sets RateLimitPrincipal
            .layer(SessionLayer::new(session_store, SessionConfig::default()))
            .with_state(state);

        // user-1 first request: allowed (1 token in bucket).
        let r = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/protected")
                    .header(COOKIE, "autumn.sid=sess-a")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);

        // user-1 second request: bucket exhausted → 429.
        let r = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/protected")
                    .header(COOKIE, "autumn.sid=sess-a")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);

        // user-2 first request: separate bucket → allowed.
        let r = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/protected")
                    .header(COOKIE, "autumn.sid=sess-b")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn require_auth_poll_ready_propagates() {
        use std::task::{Context, Poll};
        use tower::{Layer, Service};

        #[derive(Clone)]
        struct MockService {
            ready: bool,
            poll_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }

        impl Service<axum::extract::Request> for MockService {
            type Response = axum::response::Response;
            type Error = std::convert::Infallible;
            type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

            fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                self.poll_count
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.ready {
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                }
            }

            fn call(&mut self, _req: axum::extract::Request) -> Self::Future {
                std::future::ready(Ok(axum::response::Response::new(axum::body::Body::empty())))
            }
        }

        let layer = RequireAuth::new("user_id");
        let poll_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mock_service = MockService {
            ready: false,
            poll_count: poll_count.clone(),
        };
        let mut service = layer.layer(mock_service);

        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);

        let poll = service.poll_ready(&mut cx);
        assert!(poll.is_pending());
        assert_eq!(poll_count.load(std::sync::atomic::Ordering::SeqCst), 1);

        let mock_service_ready = MockService {
            ready: true,
            poll_count: poll_count.clone(),
        };
        let mut service_ready = layer.layer(mock_service_ready);
        let poll_ready = service_ready.poll_ready(&mut cx);
        assert!(poll_ready.is_ready());
        assert_eq!(poll_count.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn auth_rejection_into_response() {
        let rejection = AuthRejection;
        let response = rejection.into_response();
        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], 401);
        assert_eq!(json["detail"], "authentication required");
        assert_eq!(json["code"], "autumn.unauthorized");
    }

    #[test]
    fn test_auth_config_defaults() {
        let config = AuthConfig::default();
        assert_eq!(config.bcrypt_cost, DEFAULT_BCRYPT_COST);
        assert_eq!(config.session_key, "user_id");
    }

    #[tokio::test]
    async fn test_hash_password() {
        let test_input = uuid::Uuid::new_v4().to_string();

        let hash = super::hash_password(&test_input)
            .await
            .expect("Failed to hash password");
        assert!(hash.expose_secret().starts_with("$2b$"));

        let is_valid = super::verify_password(&test_input, &hash)
            .await
            .expect("Failed to verify password");
        assert!(is_valid, "Password should be verified successfully");

        let is_invalid = super::verify_password(&uuid::Uuid::new_v4().to_string(), &hash)
            .await
            .expect("Failed to verify wrong password");
        assert!(!is_invalid, "Wrong password should not be verified");
    }

    #[tokio::test]
    async fn test_hash_password_empty() {
        let test_input = String::new();
        let hash = super::hash_password(&test_input)
            .await
            .expect("Failed to hash empty password");
        assert!(hash.expose_secret().starts_with("$2b$"));

        let is_valid = super::verify_password(&test_input, &hash)
            .await
            .expect("Failed to verify empty password");
        assert!(is_valid, "Empty password should be verified successfully");
    }

    #[tokio::test]
    async fn test_hash_password_long() {
        // bcrypt truncates after 72 bytes; a longer input must still hash.
        let test_input = "a".repeat(100);
        let hash = super::hash_password(&test_input)
            .await
            .expect("Failed to hash long password");
        assert!(hash.expose_secret().starts_with("$2b$"));

        let is_valid = super::verify_password(&test_input, &hash)
            .await
            .expect("Failed to verify long password");
        assert!(is_valid, "Long password should be verified successfully");
    }

    #[tokio::test]
    async fn test_hash_password_unicode() {
        let test_input = format!("{}🚀my_secrët_passwörd🔑", uuid::Uuid::new_v4());
        let hash = super::hash_password(&test_input)
            .await
            .expect("Failed to hash unicode password");
        assert!(hash.expose_secret().starts_with("$2b$"));

        let is_valid = super::verify_password(&test_input, &hash)
            .await
            .expect("Failed to verify unicode password");
        assert!(is_valid, "Unicode password should be verified successfully");
    }

    #[tokio::test]
    async fn test_verify_password_invalid_hash() {
        let test_input = uuid::Uuid::new_v4().to_string();

        let result = super::verify_password(
            &test_input,
            &super::PasswordDigest::new("invalid_hash_string"),
        )
        .await;
        assert!(result.is_err() || !result.unwrap());

        let result2 =
            super::verify_password(&test_input, &super::PasswordDigest::new("$2b$04$")).await;
        assert!(result2.is_err() || !result2.unwrap());
    }
}

// ── HttpRequestBuilder interceptor task-local scope tests ────────────────────

#[cfg(feature = "oauth2")]
#[cfg(test)]
mod http_interceptor_task_local_tests {
    use crate::interceptor::{ACTIVE_HTTP_INTERCEPTORS, HttpInterceptor, HttpInterceptorFuture};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct FlagInterceptor {
        fired: Arc<AtomicBool>,
    }

    impl HttpInterceptor for FlagInterceptor {
        fn intercept<'a>(
            &'a self,
            req: reqwest::Request,
            next: &'a dyn Fn(reqwest::Request) -> HttpInterceptorFuture<'a>,
        ) -> HttpInterceptorFuture<'a> {
            self.fired.store(true, Ordering::SeqCst);
            next(req)
        }
    }

    /// Proves the task-local scope contract: when `ACTIVE_HTTP_INTERCEPTORS` is
    /// set via `.scope()` (as `run_one_off_task_mode` must do), the interceptor
    /// fires on every `HttpRequestBuilder::send` call within that scope.
    #[tokio::test]
    async fn http_request_builder_send_fires_interceptor_inside_scope() {
        let fired = Arc::new(AtomicBool::new(false));
        let interceptor: Arc<dyn HttpInterceptor> = Arc::new(FlagInterceptor {
            fired: Arc::clone(&fired),
        });

        let client = reqwest::Client::new();
        let http_client = super::HttpClient::new(client);

        ACTIVE_HTTP_INTERCEPTORS
            .scope(vec![interceptor], async {
                let _ = http_client
                    .get("http://127.0.0.1:54321/noreply")
                    .send()
                    .await;
            })
            .await;

        assert!(
            fired.load(Ordering::SeqCst),
            "interceptor must fire when ACTIVE_HTTP_INTERCEPTORS scope is established"
        );
    }

    /// Proves the regression: without a scope, the interceptor is silently
    /// skipped. The fix in `run_one_off_task_mode` wraps the task handler in
    /// `ACTIVE_HTTP_INTERCEPTORS.scope(...)` so that registered interceptors are
    /// always active during task execution.
    #[tokio::test]
    async fn http_request_builder_send_skips_interceptor_outside_scope() {
        let fired = Arc::new(AtomicBool::new(false));
        let _interceptor: Arc<dyn HttpInterceptor> = Arc::new(FlagInterceptor {
            fired: Arc::clone(&fired),
        });

        let client = reqwest::Client::new();
        let http_client = super::HttpClient::new(client);
        let _ = http_client
            .get("http://127.0.0.1:54321/noreply")
            .send()
            .await;

        assert!(
            !fired.load(Ordering::SeqCst),
            "interceptor must NOT fire when ACTIVE_HTTP_INTERCEPTORS scope is absent"
        );
    }
}

#[cfg(test)]
mod api_token_tests {
    use std::sync::Arc;

    use http::StatusCode;

    use super::{
        ApiToken, ApiTokenStore, InMemoryApiTokenStore, PrincipalId, RequireApiToken,
        hash_api_token, issue_api_token, revoke_api_token,
    };

    struct FailingApiTokenStore;

    impl ApiTokenStore for FailingApiTokenStore {
        fn issue<'a>(
            &'a self,
            _principal_id: &'a PrincipalId,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = crate::AutumnResult<String>> + Send + 'a>,
        > {
            Box::pin(async {
                Err(crate::AutumnError::service_unavailable_msg(
                    "api token store unavailable",
                ))
            })
        }

        fn verify<'a>(
            &'a self,
            _raw_token: &'a str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = crate::AutumnResult<Option<PrincipalId>>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async {
                Err(crate::AutumnError::service_unavailable_msg(
                    "api token store unavailable",
                ))
            })
        }

        fn revoke<'a>(
            &'a self,
            _raw_token: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            Box::pin(async {
                Err(crate::AutumnError::service_unavailable_msg(
                    "api token store unavailable",
                ))
            })
        }
    }

    // ── hash_api_token ───────────────────────────────────────────────────────

    #[test]
    fn hash_api_token_is_deterministic() {
        let h1 = hash_api_token("abc123");
        let h2 = hash_api_token("abc123");
        assert_eq!(h1, h2);
    }

    #[test]
    fn hash_api_token_produces_64_char_hex() {
        let hash = hash_api_token("any_raw_token");
        assert_eq!(hash.len(), 64, "SHA-256 hex must be 64 chars");
        assert!(
            hash.chars().all(|c| c.is_ascii_hexdigit()),
            "hash must be lowercase hex digits"
        );
    }

    #[test]
    fn hash_api_token_differs_from_input() {
        let raw = "my_raw_token";
        assert_ne!(hash_api_token(raw), raw);
    }

    #[test]
    fn hash_api_token_different_inputs_produce_different_hashes() {
        assert_ne!(hash_api_token("token_a"), hash_api_token("token_b"));
    }

    // ── InMemoryApiTokenStore ────────────────────────────────────────────────

    #[tokio::test]
    async fn in_memory_store_issue_returns_unique_tokens() {
        let store = InMemoryApiTokenStore::default();
        let t1 = store.issue(&PrincipalId::new("user:1")).await.unwrap();
        let t2 = store.issue(&PrincipalId::new("user:1")).await.unwrap();
        assert_ne!(t1, t2, "each issued token must be unique");
        assert!(t1.len() >= 32, "token must have sufficient entropy");
    }

    #[tokio::test]
    async fn in_memory_store_verify_returns_principal_for_valid_token() {
        let store = InMemoryApiTokenStore::default();
        let raw = store.issue(&PrincipalId::new("user:42")).await.unwrap();
        let principal = store.verify(&raw).await.unwrap();
        assert_eq!(principal, Some(PrincipalId::new("user:42")));
    }

    #[tokio::test]
    async fn in_memory_store_verify_returns_none_for_unknown_token() {
        let store = InMemoryApiTokenStore::default();
        let result = store.verify("not_a_real_token").await.unwrap();
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn in_memory_store_revoke_invalidates_token() {
        let store = InMemoryApiTokenStore::default();
        let raw = store.issue(&PrincipalId::new("user:7")).await.unwrap();
        assert_eq!(
            store.verify(&raw).await.unwrap(),
            Some(PrincipalId::new("user:7")),
            "token must be valid before revoking"
        );
        store.revoke(&raw).await.unwrap();
        assert_eq!(store.verify(&raw).await.unwrap(), None);
    }

    #[tokio::test]
    async fn in_memory_store_raw_token_not_stored_verbatim() {
        let store = InMemoryApiTokenStore::default();
        let raw = store.issue(&PrincipalId::new("user:1")).await.unwrap();
        let tampered = format!("{raw}x");
        assert_eq!(store.verify(&tampered).await.unwrap(), None);
    }

    #[tokio::test]
    async fn issue_api_token_helper_issues_verifiable_token() {
        let store = InMemoryApiTokenStore::default();
        let raw = issue_api_token(&store, &PrincipalId::new("user:5"))
            .await
            .unwrap();
        assert_eq!(
            store.verify(&raw).await.unwrap(),
            Some(PrincipalId::new("user:5"))
        );
    }

    #[tokio::test]
    async fn revoke_api_token_helper_revokes_token() {
        let store = InMemoryApiTokenStore::default();
        let raw = store.issue(&PrincipalId::new("user:6")).await.unwrap();
        revoke_api_token(&store, &raw).await.unwrap();
        assert_eq!(store.verify(&raw).await.unwrap(), None);
    }

    // ── Seeding a known token (issue #1970) ──────────────────────────────────

    #[tokio::test]
    async fn with_token_seeds_token_resolvable_through_same_path() {
        // A seeded token uses the same hashing and lookup as a minted one.
        let store = InMemoryApiTokenStore::default().with_token("known-dev-token", "user:dev");
        assert_eq!(
            store.verify("known-dev-token").await.unwrap(),
            Some(PrincipalId::new("user:dev")),
        );
        assert_eq!(store.verify("known-dev-tokenx").await.unwrap(), None);
        let verified = store
            .verify_scoped("known-dev-token")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(verified.principal_id, "user:dev");
        assert!(verified.scopes.is_empty());
        store.revoke("known-dev-token").await.unwrap();
        assert_eq!(store.verify("known-dev-token").await.unwrap(), None);
    }

    #[tokio::test]
    async fn with_scoped_token_seeds_scopes_via_verify_scoped() {
        let granted = scopes(&["reports:read", "reports:write"]);
        let store = InMemoryApiTokenStore::default().with_scoped_token(
            "scoped-dev-token",
            "svc:reports",
            &granted,
        );
        let verified = store
            .verify_scoped("scoped-dev-token")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(verified.principal_id, "svc:reports");
        assert_eq!(verified.scopes, granted);
    }

    #[tokio::test]
    async fn blank_seed_token_stores_no_credential() {
        // A blank seed must store nothing: a `hash("")` credential would match a blank
        // `Authorization: Bearer ` header.
        for blank in ["", "   ", "\t\n"] {
            let store = InMemoryApiTokenStore::default().with_token(blank, "user:oops");
            assert_eq!(store.verify(blank).await.unwrap(), None);
            assert_eq!(store.verify("").await.unwrap(), None);
            assert!(store.verify_scoped(blank).await.unwrap().is_none());
            assert!(store.verify_scoped("").await.unwrap().is_none());

            let scoped = InMemoryApiTokenStore::default().with_scoped_token(
                blank,
                "svc:oops",
                &scopes(&["reports:read"]),
            );
            assert_eq!(scoped.verify(blank).await.unwrap(), None);
            assert!(scoped.verify_scoped("").await.unwrap().is_none());
        }

        // The guard drops only blank seeds.
        let store = InMemoryApiTokenStore::default().with_token("real-token", "user:ok");
        assert_eq!(
            store.verify("real-token").await.unwrap(),
            Some(PrincipalId::new("user:ok")),
        );
    }

    #[test]
    fn from_env_errors_when_variable_unset() {
        // Only the unset case: `set_var` is `unsafe` in edition 2024 and the crate forbids unsafe
        // code. The `with_token` tests cover seeding.
        const VAR: &str = "AUTUMN_TEST_MCP_TOKEN_1970_UNSET";
        assert!(std::env::var(VAR).is_err(), "test var must be unset");
        assert!(InMemoryApiTokenStore::from_env(VAR, "user:mcp").is_err());
    }

    // ── Scoped service tokens (issue #1158) ──────────────────────────────────

    use super::{
        __check_secured_scopes, ApiTokenScopes, IssueTokenSpec, issue_scoped_api_token,
        list_api_tokens, rotate_api_token,
    };
    use crate::time::{FixedClock, SignedDuration, TickingClock, Timestamp};

    fn scopes(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    /// A legacy store implementing only the original three methods relies on
    /// the default `verify_scoped`, which must yield empty scopes — proving the
    /// scoped surface is purely additive.
    #[derive(Default)]
    struct LegacyOnlyStore(InMemoryApiTokenStore);

    impl ApiTokenStore for LegacyOnlyStore {
        fn issue<'a>(
            &'a self,
            principal_id: &'a PrincipalId,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = crate::AutumnResult<String>> + Send + 'a>,
        > {
            self.0.issue(principal_id)
        }
        fn verify<'a>(
            &'a self,
            raw_token: &'a str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = crate::AutumnResult<Option<PrincipalId>>>
                    + Send
                    + 'a,
            >,
        > {
            self.0.verify(raw_token)
        }
        fn revoke<'a>(
            &'a self,
            raw_token: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            self.0.revoke(raw_token)
        }
    }

    #[tokio::test]
    async fn legacy_store_default_verify_scoped_yields_empty_scopes() {
        let store = LegacyOnlyStore::default();
        let raw = store.issue(&PrincipalId::new("user:1")).await.unwrap();
        let verified = store.verify_scoped(&raw).await.unwrap().unwrap();
        assert_eq!(verified.principal_id, "user:1");
        assert!(verified.scopes.is_empty());
    }

    #[tokio::test]
    async fn issue_scoped_round_trips_name_and_scopes() {
        let store = InMemoryApiTokenStore::default();
        let granted = scopes(&["posts:read", "posts:write"]);
        let raw = issue_scoped_api_token(
            &store,
            IssueTokenSpec {
                principal_id: &PrincipalId::new("service:ci"),
                name: "ci",
                scopes: &granted,
                expires_at: None,
            },
        )
        .await
        .unwrap();

        let verified = store.verify_scoped(&raw).await.unwrap().unwrap();
        assert_eq!(verified.principal_id, "service:ci");
        assert_eq!(verified.scopes, granted);

        let listed = list_api_tokens(&store, &PrincipalId::new("service:ci"))
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "ci");
        assert_eq!(listed[0].scopes, granted);
    }

    #[tokio::test]
    async fn expired_token_verifies_as_none() {
        let now: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let store = InMemoryApiTokenStore::default().with_clock(Arc::new(FixedClock::at(now)));
        let granted = scopes(&["posts:read"]);
        let raw = store
            .issue_scoped(IssueTokenSpec {
                principal_id: &PrincipalId::new("service:ci"),
                name: "ci",
                scopes: &granted,
                expires_at: Some(now - SignedDuration::from_secs(1)),
            })
            .await
            .unwrap();

        assert_eq!(store.verify(&raw).await.unwrap(), None);
        assert!(store.verify_scoped(&raw).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn unexpired_token_verifies_then_records_last_used_at() {
        let start: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let clock = TickingClock::starting_at(start);
        let store = InMemoryApiTokenStore::default().with_clock(Arc::new(clock));
        let granted = scopes(&["posts:read"]);
        let raw = store
            .issue_scoped(IssueTokenSpec {
                principal_id: &PrincipalId::new("service:ci"),
                name: "ci",
                scopes: &granted,
                expires_at: Some(start + SignedDuration::from_hours(30 * 24)),
            })
            .await
            .unwrap();

        assert!(
            list_api_tokens(&store, &PrincipalId::new("service:ci"))
                .await
                .unwrap()[0]
                .last_used_at
                .is_none()
        );

        assert!(store.verify_scoped(&raw).await.unwrap().is_some());

        assert!(
            list_api_tokens(&store, &PrincipalId::new("service:ci"))
                .await
                .unwrap()[0]
                .last_used_at
                .is_some()
        );
    }

    #[tokio::test]
    async fn list_metadata_carries_no_secret_and_reflects_revocation() {
        let store = InMemoryApiTokenStore::default();
        let granted = scopes(&["posts:read"]);
        let raw = store
            .issue_scoped(IssueTokenSpec {
                principal_id: &PrincipalId::new("service:ci"),
                name: "ci",
                scopes: &granted,
                expires_at: None,
            })
            .await
            .unwrap();

        let listed = list_api_tokens(&store, &PrincipalId::new("service:ci"))
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        // `TokenMetadata` has no field for the raw token or its hash, so nothing listed is
        // replayable.
        assert!(listed[0].revoked_at.is_none());

        store.revoke(&raw).await.unwrap();
        assert_eq!(store.verify(&raw).await.unwrap(), None);
        let listed = list_api_tokens(&store, &PrincipalId::new("service:ci"))
            .await
            .unwrap();
        assert!(listed[0].revoked_at.is_some());
    }

    #[tokio::test]
    async fn rotate_revokes_old_and_preserves_scopes() {
        let store = InMemoryApiTokenStore::default();
        let granted = scopes(&["posts:read", "posts:write"]);
        let old = store
            .issue_scoped(IssueTokenSpec {
                principal_id: &PrincipalId::new("service:ci"),
                name: "ci",
                scopes: &granted,
                expires_at: None,
            })
            .await
            .unwrap();

        let new = rotate_api_token(&store, &old).await.unwrap().unwrap();
        assert_ne!(new, old);
        assert!(store.verify_scoped(&old).await.unwrap().is_none());
        let verified = store.verify_scoped(&new).await.unwrap().unwrap();
        assert_eq!(verified.scopes, granted);
        assert_eq!(verified.principal_id, "service:ci");

        assert!(rotate_api_token(&store, "nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn check_secured_scopes_is_default_deny_and_all_must_match() {
        assert!(__check_secured_scopes(None, &[]).await.is_ok());
        let err = __check_secured_scopes(None, &["posts:write"])
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        let granted = ApiTokenScopes(scopes(&["posts:read", "posts:write"]));
        assert!(
            __check_secured_scopes(Some(&granted), &["posts:write"])
                .await
                .is_ok()
        );
        assert!(
            __check_secured_scopes(Some(&granted), &["posts:write", "posts:delete"])
                .await
                .is_err()
        );
    }

    // ── RequireApiToken middleware ───────────────────────────────────────────

    #[tokio::test]
    async fn require_api_token_rejects_missing_authorization_header() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(store));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn require_api_token_rejects_non_bearer_scheme() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(store));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(http::header::AUTHORIZATION, "Basic dXNlcjpwYXNz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn require_api_token_rejects_unknown_bearer_token() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(store));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(http::header::AUTHORIZATION, "Bearer unknown_token_xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn require_api_token_propagates_store_verify_errors() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(FailingApiTokenStore);
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(store));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(http::header::AUTHORIZATION, "Bearer valid_client_token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .map(|value| value.to_str().unwrap_or_default()),
            Some("application/problem+json")
        );

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], 503);
        assert_eq!(json["code"], "autumn.service_unavailable");
        // Server-error detail is redacted in the body (#2635).
        assert_eq!(json["detail"], "Service unavailable");
    }

    #[tokio::test]
    async fn require_api_token_allows_valid_bearer_token() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let raw = store.issue(&PrincipalId::new("user:1")).await.unwrap();
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(Arc::clone(&store)));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(http::header::AUTHORIZATION, format!("Bearer {raw}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn require_api_token_accepts_case_insensitive_bearer_scheme() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let raw = store.issue(&PrincipalId::new("user:1")).await.unwrap();

        for scheme in ["bearer", "bEaReR"] {
            let app = axum::Router::new()
                .route("/", axum::routing::get(|| async { "ok" }))
                .layer(RequireApiToken::new(Arc::clone(&store)));

            let response = app
                .oneshot(
                    http::Request::builder()
                        .uri("/")
                        .header(http::header::AUTHORIZATION, format!("{scheme} {raw}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::OK, "scheme {scheme}");
        }
    }

    #[tokio::test]
    async fn require_api_token_rejects_revoked_token() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let raw = store.issue(&PrincipalId::new("user:1")).await.unwrap();
        store.revoke(&raw).await.unwrap();
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(Arc::clone(&store)));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(http::header::AUTHORIZATION, format!("Bearer {raw}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn api_token_error_response_detail_omits_the_field_map() {
        // `detail` takes `message()`: `Display` would put the field list in it (#2587).
        let mut fields = std::collections::HashMap::new();
        fields.insert("token".to_owned(), vec!["Malformed".to_owned()]);
        let err = crate::AutumnError::validation(fields);
        assert_eq!(err.to_string(), "Validation failed: token: Malformed");

        let response: http::Response<String> = super::api_token_error_response(&err, None, None);
        let json: serde_json::Value =
            serde_json::from_str(response.body()).expect("problem+json body");
        assert_eq!(json["detail"], "Validation failed");
    }

    #[test]
    fn api_token_error_response_carries_code_and_errors_for_validation() {
        // `code` and `errors` must match the canonical render (#2635).
        let mut fields = std::collections::HashMap::new();
        fields.insert("token".to_owned(), vec!["Malformed".to_owned()]);
        let err = crate::AutumnError::validation(fields);

        let response: http::Response<String> = super::api_token_error_response(&err, None, None);
        let json: serde_json::Value =
            serde_json::from_str(response.body()).expect("problem+json body");
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(json["code"], "autumn.validation_failed");
        assert_eq!(
            json["type"],
            "https://autumn.dev/problems/validation-failed"
        );
        assert_eq!(
            json["errors"],
            serde_json::json!([{"field": "token", "messages": ["Malformed"]}]),
        );
        assert_eq!(err.code(), "autumn.validation_failed");
    }

    #[test]
    fn api_token_error_response_carries_explicit_problem_type() {
        // An explicit problem type wins over the status-derived code (#2635).
        let err = crate::AutumnError::query_timeout("query exceeded statement_timeout");

        let response: http::Response<String> = super::api_token_error_response(&err, None, None);
        let json: serde_json::Value =
            serde_json::from_str(response.body()).expect("problem+json body");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json["code"], "autumn.query_timeout");
        assert_eq!(json["type"], "https://autumn.dev/problems/query-timeout");
        assert_eq!(err.code(), "autumn.query_timeout");
    }

    #[test]
    fn api_token_error_response_reclassifies_cancelled_statements() {
        // A cancelled-statement db error renders as a redacted 503 query timeout, as through
        // `IntoResponse`, not as the assigned 500.
        let err = crate::AutumnError::internal_server_error_msg(
            "db: canceling statement due to statement timeout",
        );

        let response: http::Response<String> = super::api_token_error_response(&err, None, None);
        let json: serde_json::Value =
            serde_json::from_str(response.body()).expect("problem+json body");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json["code"], "autumn.query_timeout");
        assert_eq!(json["detail"], "Service unavailable");
    }

    #[test]
    fn api_token_error_response_stashes_details_for_exception_filters() {
        // Exception filters read `details` and `problem_type` from `AutumnErrorInfo` (#2635).
        let mut fields = std::collections::HashMap::new();
        fields.insert("token".to_owned(), vec!["Malformed".to_owned()]);
        let err = crate::AutumnError::validation(fields);

        let response: http::Response<String> = super::api_token_error_response(&err, None, None);
        let info = response
            .extensions()
            .get::<crate::middleware::AutumnErrorInfo>()
            .expect("AutumnErrorInfo in extensions");
        assert_eq!(info.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            info.details.as_ref().and_then(|m| m.get("token")),
            Some(&vec!["Malformed".to_owned()]),
        );
        // A validation error's type is derived at render time, so none is stored.
        assert_eq!(info.problem_type, None);
        let timeout_err = crate::AutumnError::query_timeout("slow");
        let timeout_response: http::Response<String> =
            super::api_token_error_response(&timeout_err, None, None);
        let timeout_info = timeout_response
            .extensions()
            .get::<crate::middleware::AutumnErrorInfo>()
            .expect("AutumnErrorInfo in extensions");
        assert_eq!(
            timeout_info.problem_type,
            Some("https://autumn.dev/problems/query-timeout")
        );
    }

    #[tokio::test]
    async fn require_api_token_401_response_has_problem_details() {
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(store));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap_or_default()),
            Some("application/problem+json")
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], 401);
        assert_eq!(json["code"], "autumn.unauthorized");
        assert!(json["detail"].as_str().is_some());
    }

    #[tokio::test]
    async fn require_api_token_401_problem_details_include_request_context() {
        use crate::middleware::RequestIdLayer;
        use axum::body::Body;
        use tower::ServiceExt;

        let store = Arc::new(InMemoryApiTokenStore::default());
        let app = axum::Router::new()
            .route("/api/private", axum::routing::get(|| async { "ok" }))
            .layer(RequireApiToken::new(store))
            .layer(RequestIdLayer::default());

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/api/private")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .expect("request id header should be present")
            .to_owned();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["request_id"], request_id);
        assert_eq!(json["instance"], "/api/private");
    }

    // ── ApiToken extractor ───────────────────────────────────────────────────

    #[tokio::test]
    async fn api_token_extractor_yields_principal_id_to_handler() {
        use axum::body::Body;
        use tower::ServiceExt;

        async fn handler(ApiToken(principal): ApiToken) -> String {
            principal.into_string()
        }

        let store = Arc::new(InMemoryApiTokenStore::default());
        let raw = store.issue(&PrincipalId::new("user:99")).await.unwrap();
        let app = axum::Router::new()
            .route("/", axum::routing::get(handler))
            .layer(RequireApiToken::new(Arc::clone(&store)));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header(http::header::AUTHORIZATION, format!("Bearer {raw}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "user:99");
    }

    #[tokio::test]
    async fn api_token_extractor_rejects_when_no_principal_in_extensions() {
        use axum::body::Body;
        use tower::ServiceExt;

        async fn handler(ApiToken(principal): ApiToken) -> String {
            principal.into_string()
        }

        let app = axum::Router::new().route("/", axum::routing::get(handler));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    // ── Composition with session auth ────────────────────────────────────────

    #[tokio::test]
    async fn api_token_and_session_auth_compose_without_conflict() {
        use axum::body::Body;
        use tower::ServiceExt;

        use crate::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};

        async fn api_handler(ApiToken(principal): ApiToken) -> String {
            principal.into_string()
        }

        let store = Arc::new(InMemoryApiTokenStore::default());
        let raw = store.issue(&PrincipalId::new("api_user")).await.unwrap();

        let session_store = MemoryStore::new();
        session_store
            .save(
                &"sess1".into(),
                std::collections::HashMap::from([("user_id".into(), "session_user".into())]),
            )
            .await
            .unwrap();

        let app = axum::Router::new()
            .route(
                "/api",
                axum::routing::get(api_handler).layer(RequireApiToken::new(Arc::clone(&store))),
            )
            .layer(SessionLayer::new(session_store, SessionConfig::default()));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/api")
                    .header(http::header::AUTHORIZATION, format!("Bearer {raw}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "api_user");
    }

    // ── poll_ready propagation ───────────────────────────────────────────────

    #[tokio::test]
    async fn require_api_token_poll_ready_propagates_to_inner() {
        use std::task::{Context, Poll};
        use tower::{Layer, Service};

        #[derive(Clone)]
        struct MockService {
            ready: bool,
        }

        impl tower::Service<axum::extract::Request> for MockService {
            type Response = axum::response::Response;
            type Error = std::convert::Infallible;
            type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

            fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                if self.ready {
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                }
            }

            fn call(&mut self, _req: axum::extract::Request) -> Self::Future {
                std::future::ready(Ok(axum::response::Response::new(axum::body::Body::empty())))
            }
        }

        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);

        let store = Arc::new(InMemoryApiTokenStore::default());
        let layer = RequireApiToken::new(store);
        let mut svc = layer.layer(MockService { ready: false });
        assert!(svc.poll_ready(&mut cx).is_pending());

        let store2 = Arc::new(InMemoryApiTokenStore::default());
        let layer2 = RequireApiToken::new(store2);
        let mut svc2 = layer2.layer(MockService { ready: true });
        assert!(svc2.poll_ready(&mut cx).is_ready());
    }

    #[tokio::test]
    async fn require_api_token_rate_limits_by_principal() {
        // RequireApiToken (outer) sets RateLimitPrincipal to the verified principal, so two
        // tokens for one principal share the inner RateLimitLayer's bucket.
        use axum::body::Body;
        use tower::ServiceExt;

        use crate::security::{KeyStrategy, RateLimitConfig, RateLimitLayer};

        let rl_config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 1,
            key_strategy: KeyStrategy::AuthenticatedPrincipal,
            ..Default::default()
        };

        let store = Arc::new(InMemoryApiTokenStore::default());
        let token_a1 = issue_api_token(&*store, &PrincipalId::new("principal-1"))
            .await
            .unwrap();
        let token_a2 = issue_api_token(&*store, &PrincipalId::new("principal-1"))
            .await
            .unwrap(); // second token, same principal
        let token_b = issue_api_token(&*store, &PrincipalId::new("principal-2"))
            .await
            .unwrap();

        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(RateLimitLayer::from_config(&rl_config)) // inner — reads principal
            .layer(RequireApiToken::new(Arc::clone(&store))); // outer — sets RateLimitPrincipal

        // principal-1, first token: allowed.
        let r = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header("authorization", format!("Bearer {token_a1}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);

        // principal-1, different token: shares the same bucket → 429.
        let r = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header("authorization", format!("Bearer {token_a2}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "second token for the same principal must share the rate-limit bucket"
        );

        // principal-2: separate bucket → allowed.
        let r = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header("authorization", format!("Bearer {token_b}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn require_api_token_sets_rate_limit_principal() {
        use axum::body::Body;
        use tower::ServiceExt;

        use crate::security::RateLimitPrincipal;

        async fn handler(
            axum::Extension(principal): axum::Extension<RateLimitPrincipal>,
        ) -> String {
            principal.0.into_string()
        }

        let store = Arc::new(InMemoryApiTokenStore::default());
        let raw = issue_api_token(&*store, &PrincipalId::new("agent:bot"))
            .await
            .unwrap();

        let app = axum::Router::new()
            .route("/", axum::routing::get(handler))
            .layer(RequireApiToken::new(Arc::clone(&store)));

        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/")
                    .header("authorization", format!("Bearer {raw}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "agent:bot");
    }
}

// ── OAuth2 unit tests (separate module for clean imports) ─────────────────────

#[cfg(feature = "oauth2")]
#[cfg(test)]
mod oauth2_unit_tests {
    use std::collections::HashMap;

    use super::{
        AuthConfig, OAuth2ProviderConfig, OAuthLinkingPolicy, oauth2_authorize_url, provider_preset,
    };

    #[allow(dead_code)]
    fn make_provider(authorize_url: &str) -> OAuth2ProviderConfig {
        OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: authorize_url.into(),
            token_url: "https://idp.example/token".into(),
            userinfo_url: None,
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: "openid profile".into(),
            issuer: None,
            jwks_url: None,
            discovery_url: None,
        }
    }

    #[test]
    fn provider_config_debug_hides_the_client_secret() {
        let mut provider = make_provider("https://idp.example/authorize");
        provider.client_secret = "oauth-client-secret".into();
        let debug = format!("{provider:?}");
        assert!(!debug.contains("oauth-client-secret"), "{debug}");
        assert!(debug.contains("cid"), "{debug}");
    }

    #[test]
    fn callback_and_token_response_debug_hide_the_secrets() {
        let callback = super::OAuth2Callback {
            code: "authorization-code-secret".into(),
            state: "state-token-secret".into(),
        };
        let debug = format!("{callback:?}");
        assert!(!debug.contains("authorization-code-secret"), "{debug}");
        assert!(!debug.contains("state-token-secret"), "{debug}");

        let response = super::OAuth2TokenResponse {
            access_token: "access-token-secret".into(),
            token_type: Some("Bearer".into()),
            id_token: Some("id-token-secret".into()),
        };
        let debug = format!("{response:?}");
        assert!(!debug.contains("access-token-secret"), "{debug}");
        assert!(!debug.contains("id-token-secret"), "{debug}");
        assert!(debug.contains("Bearer"), "{debug}");
    }

    #[test]
    fn provider_preset_google_returns_oidc_config() {
        let preset = provider_preset("google").expect("google preset must exist");
        assert!(
            !preset.authorize_url.is_empty(),
            "google authorize_url must not be empty"
        );
        assert!(
            !preset.token_url.is_empty(),
            "google token_url must not be empty"
        );
        assert!(
            preset.discovery_url.is_some(),
            "google must have discovery_url for OIDC"
        );
        assert!(
            preset.scope.contains("openid"),
            "google preset scope must include openid: {}",
            preset.scope
        );
        assert!(
            preset.scope.contains("email"),
            "google preset scope must include email: {}",
            preset.scope
        );
        assert_eq!(
            preset.client_id, "",
            "client_id must be empty in preset (user fills in)"
        );
        assert_eq!(
            preset.client_secret, "",
            "client_secret must be empty in preset"
        );
        assert_eq!(
            preset.redirect_uri, "",
            "redirect_uri must be empty in preset"
        );
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn provider_preset_github_returns_pure_oauth2_config() {
        let preset = provider_preset("github").expect("github preset must exist");
        assert!(
            !preset.authorize_url.is_empty(),
            "github authorize_url must not be empty"
        );
        assert!(
            !preset.token_url.is_empty(),
            "github token_url must not be empty"
        );
        assert!(
            preset.userinfo_url.is_some(),
            "github must have userinfo_url (it is not OIDC)"
        );
        assert!(
            preset.discovery_url.is_none(),
            "github must NOT have discovery_url (pure OAuth2)"
        );
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn provider_preset_microsoft_returns_oidc_config() {
        let preset = provider_preset("microsoft").expect("microsoft preset must exist");
        assert!(
            !preset.authorize_url.is_empty(),
            "microsoft authorize_url must not be empty"
        );
        assert!(
            preset.discovery_url.is_some(),
            "microsoft must have discovery_url for OIDC"
        );
        assert!(
            preset.scope.contains("openid"),
            "microsoft preset scope must include openid: {}",
            preset.scope
        );
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn provider_preset_unknown_returns_none() {
        assert!(
            provider_preset("nonexistent_provider_xyz").is_none(),
            "unknown provider must return None"
        );
    }

    #[cfg(feature = "oauth2")]
    #[tokio::test]
    async fn oauth2_authorize_url_includes_pkce_code_challenge() {
        let session = crate::session::Session::new_for_test("s1".into(), HashMap::new());
        let provider = OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: "https://idp.example/authorize".into(),
            token_url: "https://idp.example/token".into(),
            userinfo_url: None,
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: "openid profile".into(),
            issuer: None,
            jwks_url: None,
            discovery_url: None,
        };
        let url = oauth2_authorize_url(&session, "testprovider", &provider)
            .await
            .unwrap();
        assert!(
            url.contains("code_challenge="),
            "PKCE code_challenge must be present in URL: {url}"
        );
        assert!(
            url.contains("code_challenge_method=S256"),
            "PKCE method must be S256: {url}"
        );
        assert!(
            session
                .get("oauth2:testprovider:code_verifier")
                .await
                .is_some(),
            "code_verifier must be stored in session for later exchange"
        );
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn oauth2_provider_config_has_discovery_url_field() {
        let provider = OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: "https://idp.example/authorize".into(),
            token_url: "https://idp.example/token".into(),
            userinfo_url: None,
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: String::new(),
            issuer: None,
            jwks_url: None,
            discovery_url: Some("https://idp.example".into()),
        };
        assert_eq!(
            provider.discovery_url.as_deref(),
            Some("https://idp.example"),
            "discovery_url must be accessible as a field"
        );
    }

    #[cfg(feature = "oauth2")]
    #[test]
    fn auth_config_has_oauth_linking_policy() {
        let config = AuthConfig::default();
        assert!(
            matches!(
                config.oauth_linking_policy,
                OAuthLinkingPolicy::CreateAccount
            ),
            "default linking policy must be CreateAccount"
        );
    }
}

#[cfg(all(test, feature = "oauth2"))]
mod oauth_http_client_tests {
    use super::{OAuth2Callback, OAuth2ProviderConfig, oauth_http_client, oauth2_finish_login};
    use axum::serve::ListenerExt as _;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// A provider without `id_token`s that keeps connections alive. Returns
    /// its base URL and the number of connections it accepted.
    async fn spawn_provider() -> (String, Arc<AtomicUsize>) {
        let router = axum::Router::new()
            .route(
                "/token",
                axum::routing::post(|| async { r#"{"access_token":"at"}"# }),
            )
            .route(
                "/userinfo",
                axum::routing::get(|| async { r#"{"sub":"42"}"# }),
            );
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::clone(&connections);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the provider");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let listener = listener.tap_io(move |_| {
            accepted.fetch_add(1, Ordering::SeqCst);
        });
        tokio::spawn(async move { axum::serve(listener, router).await });
        (base, connections)
    }

    async fn login(base: &str) -> String {
        let session = crate::session::Session::new_for_test(
            "s1".into(),
            HashMap::from([
                ("oauth2:idp:state".to_owned(), "state".to_owned()),
                ("oauth2:idp:code_verifier".to_owned(), "verifier".to_owned()),
            ]),
        );
        let provider = OAuth2ProviderConfig {
            client_id: "cid".into(),
            client_secret: "secret".into(),
            authorize_url: format!("{base}/authorize"),
            token_url: format!("{base}/token"),
            userinfo_url: Some(format!("{base}/userinfo")),
            redirect_uri: "http://localhost:3000/callback".into(),
            scope: String::new(),
            issuer: None,
            jwks_url: None,
            discovery_url: None,
        };
        let callback = OAuth2Callback {
            code: "code".into(),
            state: "state".into(),
        };
        oauth2_finish_login(&session, "idp", &provider, &callback)
            .await
            .expect("the login finishes")
            .subject
    }

    /// Both requests of a login, and later logins, share a connection. The
    /// bound is loose because a test on another runtime can replace the kept
    /// client while this one runs.
    #[tokio::test]
    async fn logins_reuse_the_connection_to_the_provider() {
        const LOGINS: usize = 20;
        let (base, connections) = spawn_provider().await;
        for _ in 0..LOGINS {
            assert_eq!(login(&base).await, "42");
        }
        let opened = connections.load(Ordering::SeqCst);
        assert!(
            opened <= LOGINS,
            "{LOGINS} logins ({} requests) opened {opened} connections",
            2 * LOGINS
        );
    }

    /// A connection that a stopped runtime opened never answers, so the next
    /// runtime must not get it from the pool.
    #[test]
    fn a_runtime_does_not_get_a_connection_of_another_runtime() {
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
        };
        let provider = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("provider runtime");
        let (base, _) = provider.block_on(spawn_provider());
        let get = || async {
            let response = oauth_http_client()
                .expect("client")
                .get(&format!("{base}/userinfo"))
                .send()
                .await
                .expect("response");
            response.text().await.expect("body")
        };

        let stopped = runtime();
        assert_eq!(stopped.block_on(get()), r#"{"sub":"42"}"#);
        let body = runtime()
            .block_on(async { tokio::time::timeout(Duration::from_secs(5), get()).await })
            .expect("the second runtime gets an answer");
        assert_eq!(body, r#"{"sub":"42"}"#);
        drop(stopped);
    }
}

/// #2351 item 1, Codex review on #3222: the `OAuth2` egress guard sits at the
/// network call, not at the client.
#[cfg(all(feature = "oauth2", feature = "reporting"))]
#[cfg(test)]
mod oauth_egress_guard_tests {
    use crate::interceptor::{ACTIVE_HTTP_INTERCEPTORS, HttpInterceptor, HttpInterceptorFuture};
    use std::sync::Arc;

    /// Answers every request with a canned 200 and sends nothing.
    struct CannedInterceptor;

    impl HttpInterceptor for CannedInterceptor {
        fn intercept<'a>(
            &'a self,
            _req: reqwest::Request,
            _next: &'a dyn Fn(reqwest::Request) -> HttpInterceptorFuture<'a>,
        ) -> HttpInterceptorFuture<'a> {
            Box::pin(async {
                Ok(reqwest::Response::from(http::Response::new(
                    reqwest::Body::from("{}"),
                )))
            })
        }
    }

    fn scope() -> Arc<crate::capsule::CaptureScope> {
        Arc::new(crate::capsule::CaptureScope::new(
            "oauth".to_owned(),
            Arc::new(crate::capsule::CaptureSettings::default()),
            Arc::new(crate::log::filter::ParameterFilter::default()),
        ))
    }

    #[tokio::test]
    async fn a_request_an_interceptor_answers_keeps_the_capsule_complete() {
        let scope = scope();
        let client = super::oauth_http_client().expect("client");
        let sent = crate::capsule::capture::with_capture_scope(Arc::clone(&scope), async {
            ACTIVE_HTTP_INTERCEPTORS
                .scope(
                    vec![Arc::new(CannedInterceptor) as Arc<dyn HttpInterceptor>],
                    async { client.get("http://127.0.0.1:54321/token").send().await },
                )
                .await
        })
        .await;
        assert!(sent.expect("canned response").status().is_success());
        assert!(!scope.is_truncated(), "nothing reached the network");
    }

    #[tokio::test]
    async fn a_request_sent_to_the_network_marks_the_capsule_incomplete() {
        let scope = scope();
        let client = super::oauth_http_client().expect("client");
        crate::capsule::capture::with_capture_scope(Arc::clone(&scope), async {
            let _ = client.get("http://127.0.0.1:54321/token").send().await;
        })
        .await;
        assert!(scope.is_truncated());
    }

    #[tokio::test]
    async fn a_replay_refuses_the_network_call_but_not_an_answered_one() {
        let tape = Arc::new(crate::capsule::ReplayEffects::new(
            crate::capsule::CapsuleEffects::default(),
        ));
        let client = super::oauth_http_client().expect("client");
        let (refused, answered) = crate::capsule::with_effect_tape(tape, async {
            let refused = client.get("http://127.0.0.1:54321/token").send().await;
            let answered = ACTIVE_HTTP_INTERCEPTORS
                .scope(
                    vec![Arc::new(CannedInterceptor) as Arc<dyn HttpInterceptor>],
                    async { client.get("http://127.0.0.1:54321/token").send().await },
                )
                .await;
            (refused, answered)
        })
        .await;
        let refused = refused.expect_err("a replay refuses the network call");
        assert_eq!(
            refused.status(),
            Some(reqwest::StatusCode::SERVICE_UNAVAILABLE),
            "refused before the network: {refused}"
        );
        assert!(answered.expect("canned response").status().is_success());
    }
}
