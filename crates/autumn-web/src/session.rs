//! Cookie-based session management for Autumn applications.
//!
//! Provides a [`Session`] extractor that gives handlers access to a
//! per-user key-value store backed by a server-side [`SessionStore`].
//! Session IDs are transmitted via a configurable cookie (default:
//! `autumn.sid`).
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use autumn_web::prelude::*;
//! use autumn_web::session::Session;
//!
//! #[get("/dashboard")]
//! async fn dashboard(session: Session) -> AutumnResult<String> {
//!     let user = session.get("user_id").await.unwrap_or_default();
//!     Ok(format!("Hello, {user}"))
//! }
//!
//! #[post("/login")]
//! async fn login(session: Session) -> &'static str {
//!     session.insert("user_id", "alice").await;
//!     "logged in"
//! }
//!
//! #[post("/logout")]
//! async fn logout(session: Session) -> &'static str {
//!     session.clear().await;
//!     "logged out"
//! }
//! ```
//!
//! ## Architecture
//!
//! The session system has three components:
//!
//! 1. **[`SessionStore`]** trait -- pluggable storage backend.
//! 2. **[`MemoryStore`]** -- default in-memory implementation (suitable for
//!    development; data is lost on restart).
//! 3. **[`SessionLayer`]** -- Tower middleware that loads/saves sessions and
//!    manages the session cookie.
//!
//! ## Configuration
//!
//! Configure via `autumn.toml`:
//!
//! ```toml
//! [session]
//! backend = "memory"
//! cookie_name = "autumn.sid"
//! max_age_secs = 86400       # 24 hours
//! secure = true               # default: false in the dev profile, else true
//! same_site = "Lax"
//!
//! [session.redis]
//! url = "redis://127.0.0.1:6379"
//! key_prefix = "autumn:sessions"
//! ```
//!
//! Or via environment variables: `AUTUMN_SESSION__BACKEND`,
//! `AUTUMN_SESSION__COOKIE_NAME`, `AUTUMN_SESSION__MAX_AGE_SECS`,
//! `AUTUMN_SESSION__REDIS__URL`, etc.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::{FromRequestParts, Request};
use axum::response::{IntoResponse, Response};
use http::HeaderValue;
use http::StatusCode;
use http::header::{COOKIE, SET_COOKIE};
use http::request::Parts;
use thiserror::Error;
use tokio::sync::RwLock;
use tower::{Layer, Service};
use uuid::Uuid;
use uuid::fmt::Hyphenated;

use crate::auth::TokenDigest;

mod id;
pub use id::SessionId;

// ── Session data ────────────────────────────────────────────────

/// A handle to the current request's session data.
///
/// Obtained via the [`Session`] Axum extractor. All reads and writes
/// go through interior mutability so the extractor can be shared.
///
/// Changes are written back to the store automatically when the
/// response is sent (via [`SessionLayer`]).
#[derive(Clone, Debug)]
pub struct Session {
    inner: Arc<RwLock<SessionInner>>,
    /// Entropy source used to mint rotated session ids. Defaults to
    /// [`crate::entropy::OsEntropy`]; the session layer threads the app's seeded
    /// source in so id rotation replays deterministically under a fixed seed.
    entropy: Arc<dyn crate::entropy::Entropy>,
}

struct SessionInner {
    id: HeldId,
    old_id: Option<SessionId>,
    /// Every id the session held before the current one, oldest first.
    prior_ids: Vec<SessionId>,
    data: HashMap<String, String>,
    cookie_backed: bool,
    scope_source: ScopeSource,
    dirty: bool,
    destroyed: bool,
}

/// A session id.
///
/// The layer mints an id for every request that has no stored session, and
/// most of those requests never read it: the session stays clean, so nothing
/// is saved and no cookie is sent. A minted id therefore stays a [`Uuid`]
/// until something asks for its text.
enum HeldId {
    /// An id the layer drew from its entropy source for this request.
    Minted(Uuid),
    /// An id that arrived as text: from the request cookie, from a caller, or
    /// from a rotation.
    Text(String),
}

impl HeldId {
    /// Length of a minted id's text.
    const MINTED_LEN: usize = Hyphenated::LENGTH;

    /// The id as text. A minted id is written to `buffer` in the form
    /// [`Uuid`]'s `Display` gives: lowercase and hyphenated.
    fn as_str<'a>(&'a self, buffer: &'a mut [u8; Self::MINTED_LEN]) -> &'a str {
        match self {
            Self::Minted(uuid) => uuid.as_hyphenated().encode_lower(buffer),
            Self::Text(text) => text,
        }
    }

    /// The id as an owned string.
    fn to_text(&self) -> String {
        self.as_str(&mut [0; Self::MINTED_LEN]).to_owned()
    }

    /// The id as a public [`SessionId`].
    fn to_id(&self) -> SessionId {
        SessionId::from(self.to_text())
    }

    /// The id as an owned string, without a copy when it is already text.
    fn into_text(self) -> String {
        match self {
            Self::Minted(_) => self.to_text(),
            Self::Text(text) => text,
        }
    }
}

/// Redacted, as [`SessionId`]'s is: the id is a bearer secret.
impl std::fmt::Debug for HeldId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionId(<redacted>)")
    }
}

/// Prints the session's id and state. The idempotency scope source is left
/// out: it is bookkeeping for the idempotency layer, not session state.
#[allow(
    clippy::missing_fields_in_debug,
    reason = "the scope source is left out so the debug text shows session state only"
)]
impl std::fmt::Debug for SessionInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionInner")
            .field("id", &self.id)
            .field("old_id", &self.old_id)
            .field("prior_ids", &self.prior_ids)
            .field("data", &self.data)
            .field("cookie_backed", &self.cookie_backed)
            .field("dirty", &self.dirty)
            .field("destroyed", &self.destroyed)
            .finish()
    }
}

/// Where the session ids that scope an idempotency storage key come from.
///
/// The session layer decides this once, when it builds the session, and the
/// idempotency layer reads it only for a mutation that carries an
/// `Idempotency-Key`. No other request pays for it.
// The payloads are read only by the idempotency layer.
#[cfg_attr(not(feature = "idempotency"), allow(dead_code))]
enum ScopeSource {
    /// The session itself: its current id when it is cookie-backed. This is a
    /// request with no session cookie, and a session built by hand.
    Own,
    /// The request cookie named a stored session. The scope is the id the
    /// session was loaded with, whatever it is rotated to later.
    LoadedCookie,
    /// The request cookie named no stored session. There is no session id to
    /// scope by, and the id the cookie carried is the stale id.
    StaleCookie(String),
    /// This layer saw no cookie, and the request already carried the session
    /// of an outer session layer. The scope is what that layer's cookie
    /// resolved to.
    OuterLayer(Session),
}

impl Session {
    /// Create a session for testing purposes.
    #[doc(hidden)]
    #[must_use]
    pub fn new_for_test(id: String, data: HashMap<String, String>) -> Self {
        Self::new_cookie_backed(id, data)
    }

    /// Create a fresh, non-cookie-backed session for testing purposes (i.e.
    /// as [`Session::is_cookie_backed`] would report for a request with no
    /// prior session cookie).
    #[doc(hidden)]
    #[must_use]
    pub fn new_for_test_without_cookie(id: String, data: HashMap<String, String>) -> Self {
        Self::new(id, data)
    }

    fn new(id: String, data: HashMap<String, String>) -> Self {
        Self::with_cookie_state(id, data, false)
    }

    fn new_cookie_backed(id: String, data: HashMap<String, String>) -> Self {
        Self::with_cookie_state(id, data, true)
    }

    fn with_cookie_state(id: String, data: HashMap<String, String>, cookie_backed: bool) -> Self {
        Self::for_request(
            HeldId::Text(id),
            data,
            cookie_backed,
            ScopeSource::Own,
            Arc::new(crate::entropy::OsEntropy),
        )
    }

    /// A session for a request. `entropy` is the source of the session
    /// layer, so a simulation replays session-id rotation deterministically.
    fn for_request(
        id: HeldId,
        data: HashMap<String, String>,
        cookie_backed: bool,
        scope_source: ScopeSource,
        entropy: Arc<dyn crate::entropy::Entropy>,
    ) -> Self {
        Self {
            inner: Arc::new(RwLock::new(SessionInner {
                id,
                old_id: None,
                prior_ids: Vec::new(),
                data,
                cookie_backed,
                scope_source,
                dirty: false,
                destroyed: false,
            })),
            entropy,
        }
    }

    /// Attach the entropy source used to mint rotated session ids.
    #[cfg(test)]
    #[must_use]
    fn with_entropy(mut self, entropy: Arc<dyn crate::entropy::Entropy>) -> Self {
        self.entropy = entropy;
        self
    }

    /// `true` when the session has no change to save. `false` also when a
    /// task holds the write lock, because the session can still change.
    fn is_clean_now(&self) -> bool {
        self.inner
            .try_read()
            .is_ok_and(|inner| !inner.dirty && !inner.destroyed)
    }

    /// Returns the session ID.
    pub async fn id(&self) -> SessionId {
        self.inner.read().await.id.to_id()
    }

    /// Run `read` on the session that decides the idempotency scope: this
    /// one, or the session of the outer layer it defers to. The flag is
    /// `true` for an outer layer's session.
    #[cfg_attr(not(feature = "idempotency"), allow(dead_code))]
    async fn with_scope_source<T>(&self, read: impl Fn(&SessionInner, bool) -> T) -> T {
        let mut outer: Option<Self> = None;
        loop {
            let next = {
                let inner = outer.as_ref().unwrap_or(self).inner.read().await;
                match &inner.scope_source {
                    ScopeSource::OuterLayer(next) => next.clone(),
                    ScopeSource::Own | ScopeSource::LoadedCookie | ScopeSource::StaleCookie(_) => {
                        return read(&inner, outer.is_some());
                    }
                }
            };
            outer = Some(next);
        }
    }

    /// The session id an idempotency storage key is scoped by, or `None` for
    /// a request that presented no stored session.
    ///
    /// For a session the layer loaded from the request cookie, this is the id
    /// the cookie carried, also after [`Session::rotate_id`]: a retry of the
    /// same request presents the same cookie. A cookie-backed session built by
    /// hand reports the id it has now.
    #[cfg_attr(not(feature = "idempotency"), allow(dead_code))]
    pub(crate) async fn idempotency_session_id(&self) -> Option<String> {
        self.with_scope_source(|inner, outer| match &inner.scope_source {
            ScopeSource::LoadedCookie => Some(
                inner
                    .old_id
                    .clone()
                    .map_or_else(|| inner.id.to_text(), SessionId::into_string),
            ),
            ScopeSource::Own if !outer && inner.cookie_backed => Some(inner.id.to_text()),
            ScopeSource::Own | ScopeSource::StaleCookie(_) | ScopeSource::OuterLayer(_) => None,
        })
        .await
    }

    /// The id of a request cookie that named no stored session, if the
    /// request carried one. An idempotency record written while that session
    /// still existed is stored under it.
    #[cfg_attr(not(feature = "idempotency"), allow(dead_code))]
    pub(crate) async fn idempotency_stale_cookie_id(&self) -> Option<String> {
        self.with_scope_source(|inner, _| match &inner.scope_source {
            ScopeSource::StaleCookie(id) => Some(id.clone()),
            ScopeSource::Own | ScopeSource::LoadedCookie | ScopeSource::OuterLayer(_) => None,
        })
        .await
    }

    /// Returns whether this session ID came from a valid request cookie rather
    /// than being generated for the current request.
    pub async fn is_cookie_backed(&self) -> bool {
        self.inner.read().await.cookie_backed
    }

    /// Force this session to be persisted and its cookie (re)issued on the
    /// response, even though no session data was read or written.
    ///
    /// `SessionLayer` only saves the session and sends `Set-Cookie` when it
    /// is dirty; a request that only calls [`Session::id`] never dirties it.
    /// Call this before handing [`Session::id`]'s value to something that
    /// will later be used to identify this session (e.g. binding an external
    /// capability to it) — otherwise, for a session with no cookie yet, the
    /// browser never receives the cookie needed to present that same id on a
    /// later request.
    pub async fn touch(&self) {
        self.inner.write().await.dirty = true;
    }

    #[cfg_attr(not(feature = "idempotency"), allow(dead_code))]
    pub(crate) async fn has_pending_changes(&self) -> bool {
        let inner = self.inner.read().await;
        inner.dirty || inner.destroyed
    }

    /// Get a value from the session.
    pub async fn get(&self, key: &str) -> Option<String> {
        self.inner.read().await.data.get(key).cloned()
    }

    /// Apply `check` to the value of `key` without a copy. `false` when the
    /// key is absent.
    pub(crate) async fn value_matches(&self, key: &str, check: impl FnOnce(&str) -> bool) -> bool {
        self.inner
            .read()
            .await
            .data
            .get(key)
            .is_some_and(|value| check(value))
    }

    /// Insert a key-value pair into the session.
    pub async fn insert(&self, key: impl Into<String>, value: impl Into<String>) {
        let mut inner = self.inner.write().await;
        inner.data.insert(key.into(), value.into());
        inner.dirty = true;
    }

    /// Remove a key from the session, returning the previous value.
    pub async fn remove(&self, key: &str) -> Option<String> {
        let mut inner = self.inner.write().await;
        let val = inner.data.remove(key);
        if val.is_some() {
            inner.dirty = true;
        }
        val
    }

    /// Remove all data from the session (but keep the session ID).
    pub async fn clear(&self) {
        let mut inner = self.inner.write().await;
        inner.data.clear();
        inner.dirty = true;
    }

    /// Rotate the session ID, generating a new ID for the same data.
    ///
    /// This is critical to call during privilege elevation (e.g., login)
    /// to prevent Session Fixation attacks.
    ///
    /// State keyed by the old id can follow the new id with a
    /// [`SessionRotationHooks`] hook.
    pub async fn rotate_id(&self) {
        let new_id = self.entropy.uuid_v4().to_string();
        let mut inner = self.inner.write().await;
        if inner.old_id.is_none() {
            inner.old_id = Some(inner.id.to_id());
        }
        let previous = std::mem::replace(&mut inner.id, HeldId::Text(new_id));
        inner.prior_ids.push(SessionId::from(previous.into_text()));
        inner.dirty = true;
    }

    /// The id just before the latest rotation, if the id was rotated.
    pub(crate) async fn previous_id(&self) -> Option<SessionId> {
        self.inner.read().await.prior_ids.last().cloned()
    }

    /// Destroy the session entirely. A new session ID will be issued
    /// on the next request.
    pub async fn destroy(&self) {
        let mut inner = self.inner.write().await;
        inner.data.clear();
        inner.destroyed = true;
        inner.dirty = true;
    }

    /// Returns `true` if this session contains the given key.
    pub async fn contains_key(&self, key: &str) -> bool {
        self.inner.read().await.data.contains_key(key)
    }
}

impl<S> FromRequestParts<S> for Session
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        #[allow(
            clippy::expect_used,
            reason = "misconfiguration: missing SessionLayer is a setup error, surfaced eagerly"
        )]
        let session = parts
            .extensions
            .get::<Self>()
            .cloned()
            .expect("SessionLayer must be installed to use the Session extractor");
        async move { Ok(session) }
    }
}

// ── Rotation hooks ──────────────────────────────────────────────

/// A committed session-id rotation: the net hop for one request.
///
/// Several `rotate_id` calls in one request give one event, from the id the
/// request started with to the id it ended with.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionRotation {
    /// The id the request started with.
    pub old_id: SessionId,
    /// The id now stored and sent to the client.
    pub new_id: SessionId,
    /// Every id the session held during the request before `new_id`, oldest
    /// first. It starts with `old_id`. Several rotations in one request leave
    /// state under any of them, for example after a flow that moved it by hand.
    pub earlier_ids: Vec<SessionId>,
}

/// Error type a rotation hook returns.
pub type SessionRotationError = Box<dyn std::error::Error + Send + Sync>;

type RotationHookFn = dyn Fn(SessionRotation) -> Pin<Box<dyn Future<Output = Result<(), SessionRotationError>> + Send>>
    + Send
    + Sync;

/// Hooks that run after a session-id rotation is stored.
///
/// `Session::rotate_id` changes the id that server-side rows are keyed by (for
/// example a tracked-session row keyed by a digest of the id). A hook moves
/// that state to the new id, so the next request does not find a missing row.
///
/// Hooks run after the new session is saved and before the response returns.
/// They do not run for a destroyed session. A hook error is logged and does
/// not change the response.
///
/// Get the shared registry with
/// [`AppState::session_rotation_hooks`](crate::state::AppState::session_rotation_hooks).
#[derive(Clone, Default)]
pub struct SessionRotationHooks {
    hooks: Arc<std::sync::RwLock<Vec<Arc<RotationHookFn>>>>,
}

impl std::fmt::Debug for SessionRotationHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRotationHooks")
            .field("len", &self.len())
            .finish()
    }
}

impl SessionRotationHooks {
    /// Add a hook. Hooks run in registration order.
    pub fn register<F, Fut>(&self, hook: F)
    where
        F: Fn(SessionRotation) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), SessionRotationError>> + Send + 'static,
    {
        self.hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(move |rotation| Box::pin(hook(rotation))));
    }

    pub(crate) fn len(&self) -> usize {
        self.hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    async fn run(&self, rotation: &SessionRotation) {
        if self.is_empty() {
            return;
        }
        let hooks: Vec<_> = self
            .hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for hook in hooks {
            if let Err(error) = hook(rotation.clone()).await {
                tracing::error!(%error, "session rotation hook failed");
            }
        }
    }
}

// ── Session store trait ─────────────────────────────────────────

/// Pluggable session storage backend.
///
/// Implement this trait to store sessions in Redis, a database, etc.
/// The default implementation is [`MemoryStore`].
pub trait SessionStore: Send + Sync + 'static {
    /// Load session data for the given ID. Returns `None` if the session
    /// does not exist or has expired.
    fn load(
        &self,
        id: &SessionId,
    ) -> impl Future<Output = Result<Option<HashMap<String, String>>, SessionStoreError>> + Send;

    /// Save session data under the given ID.
    fn save(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> impl Future<Output = Result<(), SessionStoreError>> + Send;

    /// Save session data under `id` only if the store still holds a session
    /// for it. Returns `false`, and stores nothing, when it does not.
    ///
    /// The session layer writes a session it loaded from a cookie through
    /// this method. If another request logged the user out in the meantime,
    /// a plain [`save`](Self::save) would write the authenticated data back
    /// and make the old cookie work again.
    ///
    /// The default loads and then saves. A `destroy` between the two steps is
    /// lost, so **override it with one atomic operation** where the backend
    /// has one: `SET … XX` on Redis, `UPDATE … WHERE id = $1` on SQL.
    fn update(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> impl Future<Output = Result<bool, SessionStoreError>> + Send {
        async move {
            if self.load(id).await?.is_none() {
                return Ok(false);
            }
            self.save(id, data).await?;
            Ok(true)
        }
    }

    /// Delete session data for the given ID.
    fn destroy(&self, id: &SessionId)
    -> impl Future<Output = Result<(), SessionStoreError>> + Send;

    /// The app revoked the sessions with these digests.
    ///
    /// A digest is the lowercase hex SHA-256 of a session id. Session tracking
    /// from `autumn generate auth` stores only the digest, so a revocation
    /// cannot call [`destroy`](Self::destroy) with the id.
    ///
    /// Implement this in a store that copies session data to a place that does
    /// not see the app's revocation check, for example an edge store. Remove
    /// each copy, and do not write it again for that digest. Return an error
    /// when a copy can still be live, so that the caller does not revoke. A
    /// store that wraps another store must forward the call.
    ///
    /// The default does nothing. The record in this store then stays until it
    /// expires or `require_tracked_session` destroys it.
    ///
    /// Call [`revoke_digests`] to reach this method.
    fn revoke_digests(
        &self,
        digests: &[TokenDigest],
    ) -> impl Future<Output = Result<(), SessionStoreError>> + Send {
        let _ = digests;
        std::future::ready(Ok(()))
    }
}

/// The store from `AppBuilder::with_session_store`, in the [`AppState`].
///
/// [`AppState`]: crate::AppState
struct InstalledStore(Arc<dyn BoxedSessionStore>);

/// Make a custom store reachable from [`revoke_digests`].
///
/// The built-in stores hold no copies, so they are not installed.
pub(crate) fn install_store(state: &crate::AppState, store: Option<&Arc<dyn BoxedSessionStore>>) {
    if let Some(store) = store {
        state.insert_extension(InstalledStore(Arc::clone(store)));
    }
}

/// Tell the app's session store that the sessions with these digests are
/// revoked. See [`SessionStore::revoke_digests`].
///
/// Call this inside the transaction that deletes the tracked session rows,
/// after the delete. If it fails, roll back: the rows stay and the user can
/// try again. Without a custom store it does nothing.
///
/// ```rust,no_run
/// use autumn_web::auth::TokenDigest;
///
/// # async fn f(state: autumn_web::AppState, deleted: Vec<TokenDigest>)
/// # -> Result<(), autumn_web::session::SessionStoreError> {
/// autumn_web::session::revoke_digests(&state, &deleted).await?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns the store's error. A copy of a session can then still be live.
pub async fn revoke_digests(
    state: &crate::AppState,
    digests: &[TokenDigest],
) -> Result<(), SessionStoreError> {
    if digests.is_empty() {
        return Ok(());
    }
    let Some(store) = state.extension::<InstalledStore>() else {
        return Ok(());
    };
    store
        .0
        .boxed_revoke_digests(digests)
        .await
        .inspect_err(|error| {
            tracing::error!(%error, sessions = digests.len(), "session revocation failed");
        })
}

/// An error that occurred during a session store operation.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("{message}")]
pub struct SessionStoreError {
    message: String,
}

impl SessionStoreError {
    /// Create a new session store error from an underlying backend error.
    #[must_use]
    pub fn backend(operation: &'static str, error: impl std::fmt::Display) -> Self {
        Self {
            message: format!("{operation} failed: {error}"),
        }
    }
}

// ── In-memory store ─────────────────────────────────────────────

/// In-memory session store. Suitable for development and testing.
///
/// All data is lost when the process exits. For production use,
/// implement [`SessionStore`] backed by Redis or a database.
#[derive(Clone, Debug, Default)]
pub struct MemoryStore {
    sessions: Arc<RwLock<HashMap<String, HashMap<String, String>>>>,
}

impl MemoryStore {
    /// Create a new empty in-memory session store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SessionStore for MemoryStore {
    async fn load(
        &self,
        id: &SessionId,
    ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
        Ok(self.sessions.read().await.get(id.as_str()).cloned())
    }

    async fn save(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> Result<(), SessionStoreError> {
        self.sessions
            .write()
            .await
            .insert(id.as_str().to_owned(), data);
        Ok(())
    }

    async fn update(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> Result<bool, SessionStoreError> {
        // One write lock for the check and the write.
        Ok(self
            .sessions
            .write()
            .await
            .get_mut(id.as_str())
            .map(|stored| *stored = data)
            .is_some())
    }

    async fn destroy(&self, id: &SessionId) -> Result<(), SessionStoreError> {
        self.sessions.write().await.remove(id.as_str());
        Ok(())
    }
}

// ── Erasure bridge for runtime-installed custom stores ─────────
//
// `SessionStore` returns `impl Future`, so it is not dyn-compatible. `BoxedSessionStore` is a
// dyn-compatible shadow with a blanket impl over every `SessionStore`, and `ArcSessionStore`
// implements `SessionStore` through it, so `AppBuilder::with_session_store` can erase the
// concrete store. Users only see `SessionStore`.

pub(crate) type BoxedLoadFuture<'a> = Pin<
    Box<
        dyn Future<Output = Result<Option<HashMap<String, String>>, SessionStoreError>> + Send + 'a,
    >,
>;
pub(crate) type BoxedUnitFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), SessionStoreError>> + Send + 'a>>;

pub(crate) type BoxedUpdateFuture<'a> =
    Pin<Box<dyn Future<Output = Result<bool, SessionStoreError>> + Send + 'a>>;

pub(crate) trait BoxedSessionStore: Send + Sync + 'static {
    fn boxed_load<'a>(&'a self, id: &'a SessionId) -> BoxedLoadFuture<'a>;

    fn boxed_save<'a>(
        &'a self,
        id: &'a SessionId,
        data: HashMap<String, String>,
    ) -> BoxedUnitFuture<'a>;

    fn boxed_update<'a>(
        &'a self,
        id: &'a SessionId,
        data: HashMap<String, String>,
    ) -> BoxedUpdateFuture<'a>;

    fn boxed_destroy<'a>(&'a self, id: &'a SessionId) -> BoxedUnitFuture<'a>;

    fn boxed_revoke_digests<'a>(&'a self, digests: &'a [TokenDigest]) -> BoxedUnitFuture<'a>;
}

impl<S: SessionStore> BoxedSessionStore for S {
    fn boxed_load<'a>(&'a self, id: &'a SessionId) -> BoxedLoadFuture<'a> {
        Box::pin(SessionStore::load(self, id))
    }

    fn boxed_save<'a>(
        &'a self,
        id: &'a SessionId,
        data: HashMap<String, String>,
    ) -> BoxedUnitFuture<'a> {
        Box::pin(SessionStore::save(self, id, data))
    }

    fn boxed_update<'a>(
        &'a self,
        id: &'a SessionId,
        data: HashMap<String, String>,
    ) -> BoxedUpdateFuture<'a> {
        Box::pin(SessionStore::update(self, id, data))
    }

    fn boxed_destroy<'a>(&'a self, id: &'a SessionId) -> BoxedUnitFuture<'a> {
        Box::pin(SessionStore::destroy(self, id))
    }

    fn boxed_revoke_digests<'a>(&'a self, digests: &'a [TokenDigest]) -> BoxedUnitFuture<'a> {
        Box::pin(SessionStore::revoke_digests(self, digests))
    }
}

#[derive(Clone)]
pub(crate) struct ArcSessionStore(pub(crate) Arc<dyn BoxedSessionStore>);

impl SessionStore for ArcSessionStore {
    async fn load(
        &self,
        id: &SessionId,
    ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
        self.0.boxed_load(id).await
    }

    async fn save(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> Result<(), SessionStoreError> {
        self.0.boxed_save(id, data).await
    }

    async fn update(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> Result<bool, SessionStoreError> {
        self.0.boxed_update(id, data).await
    }

    async fn destroy(&self, id: &SessionId) -> Result<(), SessionStoreError> {
        self.0.boxed_destroy(id).await
    }

    async fn revoke_digests(&self, digests: &[TokenDigest]) -> Result<(), SessionStoreError> {
        self.0.boxed_revoke_digests(digests).await
    }
}

// ── Session configuration ───────────────────────────────────────

/// Configuration for session management.
///
/// # Defaults
///
/// | Field | Default |
/// |-------|---------|
/// | `cookie_name` | `"autumn.sid"` |
/// | `max_age_secs` | `86400` (24 hours) |
/// | `backend` | `memory` |
/// | `secure` | `true` |
/// | `same_site` | `"Lax"` |
/// | `http_only` | `true` |
/// | `path` | `"/"` |
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SessionConfig {
    /// Storage backend used for session data.
    #[serde(default)]
    pub backend: SessionBackend,

    /// Name of the session cookie.
    #[serde(default = "default_cookie_name")]
    pub cookie_name: String,

    /// Maximum age of the session cookie in seconds.
    #[serde(default = "default_max_age_secs")]
    pub max_age_secs: u64,

    /// Whether the cookie should only be sent over HTTPS. Default: `true`.
    /// The `dev` profile sets `false`, because it serves plain http on
    /// localhost.
    #[serde(default = "default_true")]
    pub secure: bool,

    /// `SameSite` attribute for the cookie.
    #[serde(default = "default_same_site")]
    pub same_site: String,

    /// Whether the cookie should be inaccessible to JavaScript.
    #[serde(default = "default_true")]
    pub http_only: bool,

    /// Path scope for the cookie.
    #[serde(default = "default_path")]
    pub path: String,

    /// Suppress the production warning for process-local session storage.
    #[serde(default)]
    pub allow_memory_in_production: bool,

    /// Redis session backend configuration.
    #[serde(default)]
    pub redis: SessionRedisConfig,
}

/// Supported session storage backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SessionBackend {
    /// In-memory storage. Resets on application restart.
    #[default]
    Memory,
    /// Redis-backed storage. Suitable for production and multi-instance deployments.
    Redis,
}

impl SessionBackend {
    pub(crate) fn from_env_value(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "memory" => Some(Self::Memory),
            "redis" => Some(Self::Redis),
            _ => None,
        }
    }
}

/// Configuration specific to the Redis session backend.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SessionRedisConfig {
    /// The Redis connection URL (e.g. `redis://127.0.0.1:6379`).
    #[serde(default)]
    pub url: Option<String>,

    /// Prefix used for session keys in Redis. Defaults to `autumn:sessions`.
    #[serde(default = "default_redis_key_prefix")]
    pub key_prefix: String,
}

impl Default for SessionRedisConfig {
    fn default() -> Self {
        Self {
            url: None,
            key_prefix: default_redis_key_prefix(),
        }
    }
}

fn default_redis_key_prefix() -> String {
    "autumn:sessions".to_owned()
}

/// Represents the resolved plan for which session backend to initialize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionBackendPlan {
    /// Use the in-memory store.
    Memory {
        /// Whether to log a warning because memory sessions are used in production.
        warn_in_production: bool,
    },
    /// Use the Redis store.
    Redis {
        /// The validated Redis connection URL.
        url: String,
        /// The prefix to use for session keys.
        key_prefix: String,
    },
}

/// Errors that can occur when resolving the session backend configuration.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionBackendConfigError {
    /// Redis was selected, but no URL was provided.
    #[error("session.backend=redis requires session.redis.url")]
    MissingRedisUrl,
    /// The provided Redis URL could not be parsed.
    #[error("session.redis.url is not a valid Redis URL: {0}")]
    InvalidRedisUrl(String),
    /// Redis was selected, but the `redis` crate feature is not enabled.
    #[error("session.backend=redis requires the `redis` feature")]
    RedisFeatureDisabled,
}

fn default_cookie_name() -> String {
    "autumn.sid".to_owned()
}
const fn default_max_age_secs() -> u64 {
    86400
}
fn default_same_site() -> String {
    "Lax".to_owned()
}
const fn default_true() -> bool {
    true
}
fn default_path() -> String {
    "/".to_owned()
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            backend: SessionBackend::default(),
            cookie_name: default_cookie_name(),
            max_age_secs: default_max_age_secs(),
            secure: true,
            same_site: default_same_site(),
            http_only: default_true(),
            path: default_path(),
            allow_memory_in_production: false,
            redis: SessionRedisConfig::default(),
        }
    }
}

impl SessionConfig {
    /// Resolve the concrete session backend plan from config.
    ///
    /// # Errors
    ///
    /// Returns [`SessionBackendConfigError`] when the configured backend is
    /// incomplete or invalid, such as Redis without a URL.
    pub fn backend_plan(
        &self,
        profile: Option<&str>,
    ) -> Result<SessionBackendPlan, SessionBackendConfigError> {
        match self.backend {
            SessionBackend::Memory => Ok(SessionBackendPlan::Memory {
                warn_in_production: is_production_profile(profile)
                    && !self.allow_memory_in_production,
            }),
            SessionBackend::Redis => {
                let Some(url) = self.redis.url.clone().filter(|url| !url.trim().is_empty()) else {
                    return Err(SessionBackendConfigError::MissingRedisUrl);
                };

                #[cfg(feature = "redis")]
                {
                    if let Err(error) = crate::redis_tls::open_client(&url) {
                        return Err(SessionBackendConfigError::InvalidRedisUrl(
                            error.to_string(),
                        ));
                    }

                    Ok(SessionBackendPlan::Redis {
                        url,
                        key_prefix: self.redis.key_prefix.clone(),
                    })
                }

                #[cfg(not(feature = "redis"))]
                {
                    let _ = url;
                    Err(SessionBackendConfigError::RedisFeatureDisabled)
                }
            }
        }
    }
}

fn is_production_profile(profile: Option<&str>) -> bool {
    matches!(profile, Some("prod" | "production"))
}

// ── Cookie helpers ──────────────────────────────────────────────

/// Extract a named cookie value from the Cookie header.
pub(crate) fn get_cookie(headers: &http::HeaderMap, name: &str) -> Option<String> {
    cookie_value(headers, name).map(str::to_owned)
}

/// The value of the cookie `name`, borrowed from the Cookie header.
///
/// `None` when no header carries the cookie, and when more than one does. A
/// header that is not visible ASCII is skipped.
fn cookie_value<'h>(headers: &'h http::HeaderMap, name: &str) -> Option<&'h str> {
    let mut found_token = None;

    for cookie_header in headers.get_all(COOKIE) {
        let Ok(cookie_str) = cookie_header.to_str() else {
            continue;
        };

        for pair in cookie_str.split(';') {
            let pair = pair.trim();
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };

            if k.trim() != name {
                continue;
            }

            if found_token.is_some() {
                // A repeated cookie name may be cookie tossing: reject it.
                return None;
            }

            found_token = Some(v.trim());
        }
    }
    found_token
}

/// Resolve a session id using the canonical cookie parser and signing-key
/// rotation rules.  Keeping this helper here prevents edge identity adapters
/// and backend plugins from growing subtly different authentication rules.
pub(crate) fn verified_session_id(
    headers: &http::HeaderMap,
    cookie_name: &str,
    signing_keys: &crate::security::config::ResolvedSigningKeys,
) -> Option<String> {
    // Borrow the cookie: only a verified id is copied out of the header.
    let raw = cookie_value(headers, cookie_name)?;
    let (id, signature) = raw.split_once('.')?;
    signing_keys
        .verify(id.as_bytes(), signature)
        .then(|| id.to_owned())
}

/// Apply the exact optional-signing policy used by [`SessionLayer`].
pub(crate) fn session_id_from_headers(
    headers: &http::HeaderMap,
    cookie_name: &str,
    signing_keys: Option<&crate::security::config::ResolvedSigningKeys>,
) -> Option<String> {
    signing_keys.map_or_else(
        || get_cookie(headers, cookie_name),
        |keys| verified_session_id(headers, cookie_name, keys),
    )
}

/// Fuzzing seam: exercise the cookie-header parser plus the signed-session
/// cookie verification path (`{session_id}.{hmac_hex}` split + HMAC verify)
/// over arbitrary bytes. Mirrors the decode performed by `SessionLayer`.
///
/// Compiled only under `--cfg fuzzing`, so the published crate is unaffected.
/// See `fuzz/fuzz_targets/session.rs`.
#[cfg(fuzzing)]
pub fn __fuzz_decode_cookie(
    cookie_header: &[u8],
    cookie_name: &str,
    secret: &[u8],
) -> Option<String> {
    let mut headers = http::HeaderMap::new();
    if let Ok(value) = http::HeaderValue::from_bytes(cookie_header) {
        headers.append(COOKIE, value);
    }
    let raw = get_cookie(&headers, cookie_name)?;
    let keys = crate::security::config::ResolvedSigningKeys::new(secret.to_vec(), Vec::new());
    let (id, sig) = raw.split_once('.')?;
    keys.verify(id.as_bytes(), sig).then(|| id.to_owned())
}

/// Build a Set-Cookie header value.
fn build_set_cookie(config: &SessionConfig, session_id: &str) -> String {
    use std::fmt::Write;
    let mut cookie = format!(
        "{}={}; Path={}",
        config.cookie_name, session_id, config.path
    );
    let _ = write!(cookie, "; Max-Age={}", config.max_age_secs);
    if config.http_only {
        cookie.push_str("; HttpOnly");
    }
    if config.secure {
        cookie.push_str("; Secure");
    }
    let _ = write!(cookie, "; SameSite={}", config.same_site);
    cookie
}

/// Build a Set-Cookie header that expires the cookie immediately.
fn build_expire_cookie(config: &SessionConfig) -> String {
    format!(
        "{}=; Path={}; Max-Age=0; HttpOnly; SameSite={}",
        config.cookie_name, config.path, config.same_site
    )
}

// ── Session layer (Tower middleware) ────────────────────────────

/// Tower [`Layer`] that manages session loading, saving, and cookie handling.
///
/// Install this on the Autumn router to enable the [`Session`] extractor.
/// The framework installs it automatically when a session store is configured.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::session::{SessionLayer, MemoryStore, SessionConfig};
///
/// let layer = SessionLayer::new(MemoryStore::new(), SessionConfig::default());
/// ```
#[derive(Clone)]
pub struct SessionLayer<S: SessionStore> {
    store: Arc<S>,
    config: Arc<SessionConfig>,
    signing_keys: Option<Arc<crate::security::config::ResolvedSigningKeys>>,
    entropy: Arc<dyn crate::entropy::Entropy>,
    tenancy_session_key: Option<Arc<str>>,
    rotation_hooks: Option<SessionRotationHooks>,
}

impl<S: SessionStore> SessionLayer<S> {
    /// Create a new session layer with the given store and configuration.
    pub fn new(store: S, config: SessionConfig) -> Self {
        Self {
            store: Arc::new(store),
            config: Arc::new(config),
            signing_keys: None,
            entropy: Arc::new(crate::entropy::OsEntropy),
            tenancy_session_key: None,
            rotation_hooks: None,
        }
    }

    /// Run `hooks` after each stored session-id rotation.
    ///
    /// `AppBuilder` sets this from the app's shared registry.
    #[must_use]
    pub fn with_rotation_hooks(mut self, hooks: SessionRotationHooks) -> Self {
        self.rotation_hooks = Some(hooks);
        self
    }

    /// Inject the entropy source used to mint new and rotated session ids.
    ///
    /// Defaults to [`crate::entropy::OsEntropy`]; the framework threads the
    /// app's seeded source here so session ids replay deterministically under a
    /// fixed simulation seed.
    #[must_use]
    pub fn with_entropy(mut self, entropy: Arc<dyn crate::entropy::Entropy>) -> Self {
        self.entropy = entropy;
        self
    }

    /// Attach signing keys so session cookies are HMAC-signed.
    ///
    /// When set, the cookie value becomes `{session_id}.{hmac_hex}`. Cookies
    /// without a valid HMAC are treated as absent (new session started).
    /// Previous keys (see `ResolvedSigningKeys`) are tried during verification
    /// so existing sessions remain valid across a key rotation.
    #[must_use]
    pub fn with_signing_keys(
        mut self,
        keys: Arc<crate::security::config::ResolvedSigningKeys>,
    ) -> Self {
        self.signing_keys = Some(keys);
        self
    }

    /// Name of the session key `[tenancy] source = "session"` reads to
    /// resolve the tenant (`[tenancy] session_key`, e.g. `"tenant_id"`).
    ///
    /// `AppBuilder` sets this automatically when `[tenancy] source ==
    /// "session"`. An app that composes `SessionLayer`,
    /// [`crate::tenancy::tenancy_middleware`] and
    /// [`crate::idempotency::IdempotencyLayer`] directly as plain tower
    /// layers, rather than through `AppBuilder`, must set it too if it also
    /// uses session-sourced tenancy — otherwise this composition is
    /// indistinguishable from one that doesn't use tenancy, and the deferred
    /// idempotency alias falls back to the tenant captured before the handler
    /// ran.
    ///
    /// When set, a request that mutates this key — an org switch, a
    /// tenant-scoped login — has its deferred idempotency replay alias keyed
    /// by the *finalized* value rather than the tenant resolved before the
    /// handler ran. Without this, a retry presenting the rotated session
    /// lands in the pre-mutation tenant's storage slot, misses the cached
    /// response, and re-executes the mutation.
    #[must_use]
    pub fn with_tenancy_session_key(mut self, key: Option<Arc<str>>) -> Self {
        self.tenancy_session_key = key;
        self
    }
}

impl<S: SessionStore + Clone, Inner> Layer<Inner> for SessionLayer<S> {
    type Service = SessionService<S, Inner>;

    fn layer(&self, inner: Inner) -> Self::Service {
        SessionService {
            inner,
            shared: Arc::new(SessionShared {
                store: Arc::clone(&self.store),
                config: Arc::clone(&self.config),
                signing_keys: self.signing_keys.clone(),
                entropy: self.entropy.clone(),
                tenancy_session_key: self.tenancy_session_key.clone(),
                rotation_hooks: self.rotation_hooks.clone(),
            }),
        }
    }
}

/// The settings of a [`SessionService`]. One `Arc` for all of them, so a
/// request clones one pointer, not six.
struct SessionShared<S> {
    store: Arc<S>,
    config: Arc<SessionConfig>,
    signing_keys: Option<Arc<crate::security::config::ResolvedSigningKeys>>,
    entropy: Arc<dyn crate::entropy::Entropy>,
    tenancy_session_key: Option<Arc<str>>,
    rotation_hooks: Option<SessionRotationHooks>,
}

/// Tower [`Service`] produced by [`SessionLayer`].
#[derive(Clone)]
pub struct SessionService<S: SessionStore, Inner> {
    inner: Inner,
    shared: Arc<SessionShared<S>>,
}

/// `true` when the response was produced by the request-timeout layer
/// cancelling the handler future (it stamps [`RequestDeadlineCancelled`]).
///
/// The session layer is applied *outer* to the timeout layer, so a cancelled
/// handler can leave the shared `Session` handle dirty with a partial mutation.
/// Persisting it would commit half-finished state (e.g. a login that set the
/// user id but never completed), so the caller skips session persistence
/// entirely when this returns `true`.
///
/// [`RequestDeadlineCancelled`]: crate::router::RequestDeadlineCancelled
fn response_was_deadline_cancelled(response: &Response) -> bool {
    response
        .extensions()
        .get::<crate::router::RequestDeadlineCancelled>()
        .is_some()
}

type BoxedResponse<E> = Pin<Box<dyn Future<Output = Result<Response, E>> + Send>>;

pin_project_lite::pin_project! {
    /// Future of [`SessionService`].
    ///
    /// A request without a session cookie calls the inner service at once,
    /// so this future holds the inner future inline: no box and no clone of
    /// the inner service (issue #2830). A box is necessary only to load a
    /// session, to save a changed session, or to finalize an idempotency
    /// commit. A session that a task still locks is also saved.
    pub struct SessionFuture<St, F, E> {
        // Private: `SessionState` is not a public type.
        #[pin]
        state: SessionState<St, F, E>,
    }
}

pin_project_lite::pin_project! {
    #[project = SessionStateProj]
    enum SessionState<St, F, E> {
        /// No cookie: the inner future, then the session to check.
        Serving {
            #[pin]
            inner: F,
            pending: Option<(Arc<SessionShared<St>>, Session)>,
        },
        /// The session changed: save it.
        Saving {
            fut: Pin<Box<dyn Future<Output = Response> + Send>>,
        },
        /// A cookie: load the session, call the inner service, save.
        Loading {
            fut: BoxedResponse<E>,
        },
    }
}

impl<St, F, E> Future for SessionFuture<St, F, E>
where
    St: SessionStore,
    F: Future<Output = Result<Response, E>>,
{
    type Output = Result<Response, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.project().state;
        loop {
            match state.as_mut().project() {
                SessionStateProj::Serving { inner, pending } => {
                    let response = std::task::ready!(inner.poll(cx))?;
                    let Some((shared, session)) = pending.take() else {
                        return Poll::Ready(Ok(response));
                    };
                    // A deadline stop saves nothing. A clean session saves
                    // nothing, unless an idempotency commit waits for it.
                    if response_was_deadline_cancelled(&response)
                        || (session.is_clean_now()
                            && !crate::idempotency::has_deferred_session_commit(&response))
                    {
                        return Poll::Ready(Ok(response));
                    }
                    state.set(SessionState::Saving {
                        fut: Box::pin(save_session(shared, session, response)),
                    });
                }
                SessionStateProj::Saving { fut } => return fut.as_mut().poll(cx).map(Ok),
                SessionStateProj::Loading { fut } => return fut.as_mut().poll(cx),
            }
        }
    }
}

/// Add the cookie that names the session `sid` to `response`.
fn append_session_cookie<St>(response: &mut Response, shared: &SessionShared<St>, sid: &SessionId) {
    let sid = sid.as_str();
    let cookie_value = shared.signing_keys.as_ref().map_or_else(
        || sid.to_owned(),
        |keys| format!("{sid}.{}", keys.sign(sid.as_bytes())),
    );
    if let Ok(val) = HeaderValue::from_str(&build_set_cookie(&shared.config, &cookie_value)) {
        response.headers_mut().append(SET_COOKIE, val);
    }
}

/// Save or destroy the session after the inner service, and add the cookie
/// to `response`. Also finalize a deferred idempotency commit.
///
/// The caller does not call this for a response that a deadline stopped:
/// the handler can have left a partial change.
async fn save_session<St: SessionStore>(
    shared: Arc<SessionShared<St>>,
    session: Session,
    mut response: Response,
) -> Response {
    let inner_guard = session.inner.read().await;
    if inner_guard.destroyed {
        // The store holds the session under the id it was loaded with.
        let stored_id = inner_guard
            .old_id
            .clone()
            .unwrap_or_else(|| inner_guard.id.to_id());
        if let Err(error) = shared.store.destroy(&stored_id).await {
            crate::idempotency::keep_deferred_session_commit_locked(&mut response);
            return session_store_unavailable_response(&error);
        }
        if let Ok(val) = HeaderValue::from_str(&build_expire_cookie(&shared.config)) {
            response.headers_mut().append(SET_COOKIE, val);
        }
        // No lock here: a destroyed session saves nothing.
        crate::idempotency::add_deferred_session_replay_key(
            &response,
            None,
            inner_guard.cookie_backed,
            None,
        );
    } else if inner_guard.dirty {
        let data = inner_guard.data.clone();
        let sid = inner_guard.id.to_id();
        let primary_replay_after_guard_denial =
            inner_guard.cookie_backed && inner_guard.old_id.is_some();
        // A session with no stored row has nothing keyed to its old id.
        let rotation = inner_guard
            .old_id
            .clone()
            .filter(|_| inner_guard.cookie_backed)
            .map(|old_id| SessionRotation {
                old_id,
                new_id: sid.clone(),
                earlier_ids: inner_guard.prior_ids.clone(),
            });
        // A retry with this session resolves its tenant (`[tenancy] source = "session"`) from
        // the data just written, which the handler (an org switch, say) may have changed since
        // the tenant was captured.
        let finalized_tenant = shared
            .tenancy_session_key
            .as_deref()
            .and_then(|key| data.get(key).cloned());
        // Lock the alias before the session is saved. A request with the
        // saved session then finds its key in flight. If a later step
        // fails, the lock stays until its TTL ends.
        if let Some(reserve) = crate::idempotency::reserve_deferred_session_replay_key(
            &response,
            Some(sid.as_str()),
            primary_replay_after_guard_denial,
            finalized_tenant.as_deref(),
        ) && let Err(error) = reserve.await
        {
            drop(inner_guard);
            tracing::error!("session alias idempotency lock failed: {error}");
            crate::idempotency::keep_deferred_session_commit_locked(&mut response);
            return crate::idempotency::persistence_failed_response();
        }
        if let Some(ref old_id) = inner_guard.old_id
            && let Err(error) = shared.store.destroy(old_id).await
        {
            drop(inner_guard);
            crate::idempotency::keep_deferred_session_commit_locked(&mut response);
            return session_store_unavailable_response(&error);
        }
        // A session that keeps its stored id must still be in the store. A
        // logout or a rotation in another request can have deleted it since
        // this request loaded it, and a write would make the old cookie work
        // again. A new or rotated session has a new id to create.
        let must_still_exist = inner_guard.cookie_backed && inner_guard.old_id.is_none();
        drop(inner_guard);
        let saved = if must_still_exist {
            shared.store.update(&sid, data).await
        } else {
            shared.store.save(&sid, data).await.map(|()| true)
        };
        let saved = match saved {
            Ok(saved) => saved,
            Err(error) => {
                crate::idempotency::keep_deferred_session_commit_locked(&mut response);
                return session_store_unavailable_response(&error);
            }
        };
        if let (Some(hooks), Some(rotation)) = (&shared.rotation_hooks, &rotation) {
            hooks.run(rotation).await;
        }
        // An ended session sends no cookie at all: the browser can already
        // hold the cookie of a newer session under the same name.
        if saved {
            append_session_cookie(&mut response, &shared, &sid);
        } else {
            tracing::debug!("session ended during the request; its changes were not saved");
        }
    }

    if let Some(finalize) = crate::idempotency::finalize_deferred_session_commit(&mut response)
        && finalize.await.is_err()
    {
        return crate::idempotency::persistence_failed_response();
    }

    response
}

impl<St, Inner> Service<Request> for SessionService<St, Inner>
where
    St: SessionStore + Clone,
    Inner: Service<Request, Response = Response> + Clone + Send + 'static,
    Inner::Future: Send + 'static,
    Inner::Error: Send + 'static,
{
    type Response = Response;
    type Error = Inner::Error;
    type Future = SessionFuture<St, Inner::Future, Inner::Error>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request) -> Self::Future {
        let shared = Arc::clone(&self.shared);
        let Some(existing_id) = session_id_from_headers(
            req.headers(),
            &shared.config.cookie_name,
            shared.signing_keys.as_deref(),
        ) else {
            // No cookie: a new session with nothing to load, so call the inner service at once.
            let id = shared.entropy.uuid_v4();
            let mut session = Session::for_request(
                HeldId::Minted(id),
                HashMap::new(),
                false,
                ScopeSource::Own,
                shared.entropy.clone(),
            );
            // With no cookie, the idempotency scope has no session id, and
            // idempotency reads the same from the new session. The exception
            // is a session layer inside another one: the request then keeps
            // the scope the outer layer's cookie resolved to.
            if let Some(outer) = req.extensions_mut().insert(session.clone()) {
                session = Session::for_request(
                    HeldId::Minted(id),
                    HashMap::new(),
                    false,
                    ScopeSource::OuterLayer(outer),
                    shared.entropy.clone(),
                );
                req.extensions_mut().insert(session.clone());
            }
            return SessionFuture {
                state: SessionState::Serving {
                    inner: self.inner.call(req),
                    pending: Some((shared, session)),
                },
            };
        };

        // The load is async, so the inner service moves into the future. Swap
        // to keep the poll_ready semantics.
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);

        SessionFuture {
            state: SessionState::Loading {
                fut: Box::pin(async move {
                    // The session carries what the cookie resolved to, for
                    // the idempotency layer to read when it needs a scope.
                    let existing_id = SessionId::from(existing_id);
                    let (session_id, data, cookie_backed, scope_source) =
                        match shared.store.load(&existing_id).await {
                            Ok(Some(data)) => (
                                HeldId::Text(existing_id.into_string()),
                                data,
                                true,
                                ScopeSource::LoadedCookie,
                            ),
                            Ok(None) => (
                                HeldId::Minted(shared.entropy.uuid_v4()),
                                HashMap::new(),
                                false,
                                ScopeSource::StaleCookie(existing_id.into_string()),
                            ),
                            Err(error) => return Ok(session_store_unavailable_response(&error)),
                        };

                    let session = Session::for_request(
                        session_id,
                        data,
                        cookie_backed,
                        scope_source,
                        shared.entropy.clone(),
                    );
                    req.extensions_mut().insert(session.clone());

                    let response = inner.call(req).await?;

                    if response_was_deadline_cancelled(&response) {
                        return Ok(response);
                    }
                    Ok(save_session(shared, session, response).await)
                }),
            },
        }
    }
}

fn session_store_unavailable_response(error: &SessionStoreError) -> Response {
    tracing::error!("session store unavailable: {error}");
    (StatusCode::SERVICE_UNAVAILABLE, "Session store unavailable").into_response()
}

/// Build the configured session layer, **monomorphized to a single type** by
/// erasing every backend behind [`ArcSessionStore`].
///
/// # Why the store type is erased here
///
/// Each backend produces a differently-typed `SessionLayer<Store>`, so before
/// this the session had to be applied through its own `Router::layer` call —
/// nothing else in a `tower-layer` tuple can have a type that varies at
/// runtime. Returning one concrete `SessionLayer<ArcSessionStore>` lets the
/// caller fold the session into `apply_middleware`'s single merged
/// `Router::layer((..))` application (issues #2193, #2198).
///
/// # What that costs, and why it is worth it
///
/// The `Arc<dyn BoxedSessionStore>` bridge adds one `Box::pin` per store
/// operation: a `load` only when the request has a session cookie, and a
/// `save`, a `destroy`, or both (a rotation) only when the session changed. In exchange it removes one whole `Router::layer`
/// nesting level, and a nesting level is not a one-off cost: `Route::call`
/// deep-clones everything below it on *every* request, so each level is
/// re-cloned by every level above it. One boxed future per store call is
/// strictly cheaper than that.
///
/// The custom-store arm already paid this cost (a user store arrives as
/// `Arc<dyn BoxedSessionStore>` and has always been wrapped); the memory and
/// Redis arms now wrap their concrete store the same way.
///
/// # Errors
///
/// Returns [`SessionBackendConfigError`] when the configured backend cannot be
/// built: a Redis backend requested without the `redis` feature compiled in, an
/// unparseable Redis URL, or the production in-memory guard rejecting the
/// configuration.
pub(crate) fn build_session_layer(
    config: &SessionConfig,
    profile: Option<&str>,
    custom_store: Option<Arc<dyn BoxedSessionStore>>,
    signing_keys: Option<Arc<crate::security::config::ResolvedSigningKeys>>,
    entropy: &Arc<dyn crate::entropy::Entropy>,
    tenancy_session_key: Option<Arc<str>>,
) -> Result<SessionLayer<ArcSessionStore>, SessionBackendConfigError> {
    // Shared tail of all three arms: entropy is always injected (determinism
    // seam, #1797), signing keys only when the app configured a secret.
    fn finish(
        store: ArcSessionStore,
        config: &SessionConfig,
        signing_keys: Option<Arc<crate::security::config::ResolvedSigningKeys>>,
        entropy: &Arc<dyn crate::entropy::Entropy>,
        tenancy_session_key: Option<Arc<str>>,
    ) -> SessionLayer<ArcSessionStore> {
        let mut layer = SessionLayer::new(store, config.clone())
            .with_entropy(Arc::clone(entropy))
            .with_tenancy_session_key(tenancy_session_key);
        if let Some(keys) = signing_keys {
            layer = layer.with_signing_keys(keys);
        }
        layer
    }

    if let Some(store) = custom_store {
        tracing::debug!(
            "Custom session store installed via with_session_store(); skipping config-driven backend selection"
        );
        // Already an `Arc<dyn BoxedSessionStore>` — no second Arc.
        return Ok(finish(
            ArcSessionStore(store),
            config,
            signing_keys,
            entropy,
            tenancy_session_key,
        ));
    }

    match config.backend_plan(profile)? {
        SessionBackendPlan::Memory { warn_in_production } => {
            if warn_in_production {
                tracing::warn!(
                    "prod profile is using in-memory sessions; set session.backend=redis or \
                     session.allow_memory_in_production=true to acknowledge the risk"
                );
            }
            Ok(finish(
                ArcSessionStore(Arc::new(MemoryStore::new())),
                config,
                signing_keys,
                entropy,
                tenancy_session_key,
            ))
        }
        SessionBackendPlan::Redis { .. } => {
            #[cfg(feature = "redis")]
            {
                let store = crate::session_redis::RedisStore::from_config(config)?;
                Ok(finish(
                    ArcSessionStore(Arc::new(store)),
                    config,
                    signing_keys,
                    entropy,
                    tenancy_session_key,
                ))
            }

            #[cfg(not(feature = "redis"))]
            {
                Err(SessionBackendConfigError::RedisFeatureDisabled)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::get;
    use http::Request as HttpRequest;
    use tower::ServiceExt;

    #[tokio::test]
    async fn touch_marks_the_session_dirty_without_reading_or_writing_data() {
        let session = Session::new_for_test_without_cookie("fresh-id".to_owned(), HashMap::new());
        assert!(
            !session.has_pending_changes().await,
            "sanity: not dirty yet"
        );

        session.touch().await;

        assert!(
            session.has_pending_changes().await,
            "touch() must dirty the session so SessionLayer persists it and sets the cookie"
        );
        assert_eq!(
            session.id().await,
            "fresh-id",
            "touch() must not change the id"
        );
    }

    /// W3 (issue #1797): a rotated session id is minted from the injected
    /// entropy source, so a fixed seed reproduces the exact rotated id and a
    /// different seed diverges.
    #[tokio::test]
    async fn rotate_id_is_deterministic_under_seeded_entropy() {
        async fn rotated(seed: u64) -> String {
            let session = Session::new_for_test_without_cookie("orig".to_owned(), HashMap::new())
                .with_entropy(crate::entropy::SeededEntropy::shared(seed));
            session.rotate_id().await;
            session.id().await.into_string()
        }

        let first = rotated(0x5eed).await;
        assert_ne!(first, "orig", "rotation changes the id");
        assert!(Uuid::parse_str(&first).is_ok(), "rotated id is a v4 UUID");
        assert_eq!(
            first,
            rotated(0x5eed).await,
            "same seed ⇒ identical rotated session id"
        );
        assert_ne!(
            rotated(1).await,
            rotated(2).await,
            "a different seed ⇒ different rotated id"
        );
    }

    #[tokio::test]
    async fn memory_store_update_writes_only_an_existing_session() {
        let store = MemoryStore::new();
        let id = SessionId::from("sess");
        let data = |value: &str| HashMap::from([("k".to_owned(), value.to_owned())]);

        assert_eq!(store.update(&id, data("new")).await, Ok(false));
        assert_eq!(store.load(&id).await, Ok(None));

        store.save(&id, data("one")).await.unwrap();
        assert_eq!(store.update(&id, data("two")).await, Ok(true));
        assert_eq!(store.load(&id).await, Ok(Some(data("two"))));

        store.destroy(&id).await.unwrap();
        assert_eq!(store.update(&id, data("three")).await, Ok(false));
        assert_eq!(store.load(&id).await, Ok(None));
    }

    /// The erased store calls the store's own atomic `update`. The default
    /// would load and save instead, which opens the race again.
    #[tokio::test]
    async fn the_erased_store_forwards_update_to_the_override() {
        struct OnlyUpdates;

        impl SessionStore for OnlyUpdates {
            async fn load(
                &self,
                _id: &SessionId,
            ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
                Err(SessionStoreError::backend("load", "not expected"))
            }

            async fn save(
                &self,
                _id: &SessionId,
                _data: HashMap<String, String>,
            ) -> Result<(), SessionStoreError> {
                Err(SessionStoreError::backend("save", "not expected"))
            }

            async fn update(
                &self,
                _id: &SessionId,
                _data: HashMap<String, String>,
            ) -> Result<bool, SessionStoreError> {
                Ok(true)
            }

            async fn destroy(&self, _id: &SessionId) -> Result<(), SessionStoreError> {
                Err(SessionStoreError::backend("destroy", "not expected"))
            }
        }

        let erased = ArcSessionStore(Arc::new(OnlyUpdates));
        assert_eq!(erased.update(&"id".into(), HashMap::new()).await, Ok(true));
    }

    /// Sentinel store for verifying that the type-erased `BoxedSessionStore`
    /// bridge actually delegates back to the user's `SessionStore` impl
    /// instead of silently picking up the default memory store.
    #[derive(Clone, Default)]
    struct SentinelStore {
        load_calls: Arc<RwLock<u32>>,
    }

    impl SessionStore for SentinelStore {
        async fn load(
            &self,
            _id: &SessionId,
        ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
            *self.load_calls.write().await += 1;
            // A recognisable payload proves the wrapper went through this impl.
            let mut data = HashMap::new();
            data.insert("from".to_owned(), "sentinel".to_owned());
            Ok(Some(data))
        }

        async fn save(
            &self,
            _id: &SessionId,
            _data: HashMap<String, String>,
        ) -> Result<(), SessionStoreError> {
            Ok(())
        }

        async fn destroy(&self, _id: &SessionId) -> Result<(), SessionStoreError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn arc_session_store_wrapper_delegates_to_inner_session_store() {
        let inner = SentinelStore::default();
        let load_counter = inner.load_calls.clone();
        let arc: Arc<dyn BoxedSessionStore> = Arc::new(inner);
        let wrapper = ArcSessionStore(arc);

        let result = wrapper
            .load(&"session-id".into())
            .await
            .expect("wrapped store should succeed");

        assert_eq!(*load_counter.read().await, 1);
        assert_eq!(
            result
                .as_ref()
                .and_then(|m| m.get("from"))
                .map(String::as_str),
            Some("sentinel"),
            "wrapper must return data from the wrapped impl, not a default"
        );
    }

    #[tokio::test]
    async fn boxed_session_store_blanket_impl_works_for_any_session_store() {
        let store = SentinelStore::default();
        let boxed: Arc<dyn BoxedSessionStore> = Arc::new(store);
        let result = boxed.boxed_load(&"session-id".into()).await.unwrap();
        assert!(result.is_some());
    }

    /// Wraps a memory store. Records each revoked digest, or refuses the
    /// revocation.
    #[derive(Clone, Default)]
    struct RevokeLog {
        inner: MemoryStore,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
        down: bool,
    }

    impl SessionStore for RevokeLog {
        async fn load(
            &self,
            id: &SessionId,
        ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
            self.inner.load(id).await
        }

        async fn save(
            &self,
            id: &SessionId,
            data: HashMap<String, String>,
        ) -> Result<(), SessionStoreError> {
            self.inner.save(id, data).await
        }

        async fn destroy(&self, id: &SessionId) -> Result<(), SessionStoreError> {
            self.inner.destroy(id).await
        }

        async fn revoke_digests(&self, digests: &[TokenDigest]) -> Result<(), SessionStoreError> {
            if self.down {
                return Err(SessionStoreError::backend("revoke", "edge down"));
            }
            self.seen
                .lock()
                .unwrap()
                .extend(digests.iter().map(|d| d.expose_secret().to_owned()));
            Ok(())
        }
    }

    fn state_with(store: impl SessionStore) -> crate::AppState {
        let state = crate::AppState::for_test();
        let store: Arc<dyn BoxedSessionStore> = Arc::new(store);
        install_store(&state, Some(&store));
        state
    }

    #[tokio::test]
    async fn revoke_digests_reaches_the_custom_store() {
        let log = RevokeLog::default();
        let state = state_with(log.clone());
        revoke_digests(&state, &[TokenDigest::new("aa"), TokenDigest::new("bb")])
            .await
            .unwrap();
        assert_eq!(*log.seen.lock().unwrap(), ["aa", "bb"]);
    }

    /// The session layer holds the store in an `ArcSessionStore`. Each call,
    /// a revocation included, must reach the store that the app installed.
    #[tokio::test]
    async fn arc_session_store_forwards_each_call_to_the_custom_store() {
        let log = RevokeLog::default();
        let arc = ArcSessionStore(Arc::new(log.clone()));
        let id = SessionId::new("arc-forwarding");
        let data = HashMap::from([("user_id".to_owned(), "7".to_owned())]);

        arc.save(&id, data.clone()).await.unwrap();
        assert_eq!(log.load(&id).await.unwrap(), Some(data.clone()));
        assert_eq!(arc.load(&id).await.unwrap(), Some(data));

        SessionStore::revoke_digests(&arc, &[TokenDigest::new("cc")])
            .await
            .unwrap();
        assert_eq!(*log.seen.lock().unwrap(), ["cc"]);

        arc.destroy(&id).await.unwrap();
        assert_eq!(log.load(&id).await.unwrap(), None);
    }

    #[tokio::test]
    async fn revoke_digests_returns_the_store_error() {
        let state = state_with(RevokeLog {
            down: true,
            ..RevokeLog::default()
        });
        assert!(
            revoke_digests(&state, &[TokenDigest::new("aa")])
                .await
                .is_err()
        );
        // Nothing to revoke: the store is not asked.
        assert!(revoke_digests(&state, &[]).await.is_ok());
    }

    #[tokio::test]
    async fn revoke_digests_is_a_no_op_for_a_store_with_no_copies() {
        let digests = [TokenDigest::new("aa")];
        let bare = crate::AppState::for_test();
        install_store(&bare, None);
        assert!(revoke_digests(&bare, &digests).await.is_ok());
        assert!(
            revoke_digests(&state_with(MemoryStore::new()), &digests)
                .await
                .is_ok()
        );
    }

    #[derive(Clone)]
    struct FailingStore {
        fail_on_load: bool,
        fail_on_save: bool,
        fail_on_destroy: bool,
    }

    impl SessionStore for FailingStore {
        async fn load(
            &self,
            _id: &SessionId,
        ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
            if self.fail_on_load {
                Err(SessionStoreError::backend("load", "boom"))
            } else {
                Ok(None)
            }
        }

        async fn save(
            &self,
            _id: &SessionId,
            _data: HashMap<String, String>,
        ) -> Result<(), SessionStoreError> {
            if self.fail_on_save {
                Err(SessionStoreError::backend("save", "boom"))
            } else {
                Ok(())
            }
        }

        async fn destroy(&self, _id: &SessionId) -> Result<(), SessionStoreError> {
            if self.fail_on_destroy {
                Err(SessionStoreError::backend("destroy", "boom"))
            } else {
                Ok(())
            }
        }
    }

    #[tokio::test]
    async fn memory_store_save_and_load() {
        let store = MemoryStore::new();
        let mut data = HashMap::new();
        data.insert("user".into(), "alice".into());
        store.save(&"sess1".into(), data).await.unwrap();

        let loaded = store.load(&"sess1".into()).await.unwrap();
        assert!(loaded.is_some());
        assert_eq!(loaded.unwrap().get("user").unwrap(), "alice");
    }

    #[tokio::test]
    async fn memory_store_destroy() {
        let store = MemoryStore::new();
        store.save(&"sess1".into(), HashMap::new()).await.unwrap();
        store.destroy(&"sess1".into()).await.unwrap();
        assert!(store.load(&"sess1".into()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn memory_store_load_missing() {
        let store = MemoryStore::new();
        assert!(store.load(&"nonexistent".into()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn session_insert_and_get() {
        let session = Session::new("test".into(), HashMap::new());
        session.insert("key", "value").await;
        assert_eq!(session.get("key").await, Some("value".to_owned()));
    }

    #[tokio::test]
    async fn session_remove() {
        let mut data = HashMap::new();
        data.insert("key".into(), "value".into());
        let session = Session::new("test".into(), data);
        let removed = session.remove("key").await;
        assert_eq!(removed, Some("value".to_owned()));
        assert!(session.get("key").await.is_none());
    }

    #[tokio::test]
    async fn session_clear() {
        let mut data = HashMap::new();
        data.insert("a".into(), "1".into());
        data.insert("b".into(), "2".into());
        let session = Session::new("test".into(), data);
        session.clear().await;
        assert!(session.get("a").await.is_none());
        assert!(session.get("b").await.is_none());
    }

    #[tokio::test]
    async fn session_contains_key() {
        let mut data = HashMap::new();
        data.insert("exists".into(), "yes".into());
        let session = Session::new("test".into(), data);
        assert!(session.contains_key("exists").await);
        assert!(!session.contains_key("missing").await);
    }

    #[tokio::test]
    async fn session_destroy_marks_destroyed() {
        let session = Session::new("test".into(), HashMap::new());
        session.insert("key", "value").await;
        session.destroy().await;
        let inner = session.inner.read().await;
        let destroyed = inner.destroyed;
        let empty = inner.data.is_empty();
        drop(inner);
        assert!(destroyed);
        assert!(empty);
    }

    #[test]
    fn get_cookie_extracts_value() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            COOKIE,
            HeaderValue::from_static("autumn.sid=abc123; other=xyz"),
        );
        assert_eq!(get_cookie(&headers, "autumn.sid"), Some("abc123".into()));
        assert_eq!(get_cookie(&headers, "other"), Some("xyz".into()));
        assert_eq!(get_cookie(&headers, "missing"), None);
    }

    #[test]
    fn get_cookie_rejects_multiple_cookies() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            COOKIE,
            HeaderValue::from_static("autumn.sid=abc123; autumn.sid=xyz456"),
        );
        assert_eq!(get_cookie(&headers, "autumn.sid"), None);

        let mut headers2 = http::HeaderMap::new();
        headers2.append(COOKIE, HeaderValue::from_static("autumn.sid=abc123"));
        headers2.append(COOKIE, HeaderValue::from_static("autumn.sid=xyz456"));
        assert_eq!(get_cookie(&headers2, "autumn.sid"), None);
    }

    #[test]
    fn build_set_cookie_contains_required_parts() {
        let config = SessionConfig::default();
        let cookie = build_set_cookie(&config, "test-id");
        assert!(cookie.contains("autumn.sid=test-id"));
        assert!(cookie.contains("Path=/"));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Lax"));
        assert!(cookie.contains("Max-Age=86400"));
    }

    #[test]
    fn build_expire_cookie_has_zero_max_age() {
        let config = SessionConfig::default();
        let cookie = build_expire_cookie(&config);
        assert!(cookie.contains("Max-Age=0"));
    }

    #[test]
    fn session_config_defaults() {
        let config = SessionConfig::default();
        assert_eq!(config.backend, SessionBackend::Memory);
        assert_eq!(config.cookie_name, "autumn.sid");
        assert_eq!(config.max_age_secs, 86400);
        assert!(config.secure);
        assert_eq!(config.same_site, "Lax");
        assert!(config.http_only);
        assert_eq!(config.path, "/");
        assert!(!config.allow_memory_in_production);
        assert!(config.redis.url.is_none());
        assert_eq!(config.redis.key_prefix, "autumn:sessions");
    }

    #[test]
    fn session_backend_plan_warns_for_prod_memory_without_ack() {
        let config = SessionConfig::default();
        let plan = config.backend_plan(Some("prod")).unwrap();
        assert_eq!(
            plan,
            SessionBackendPlan::Memory {
                warn_in_production: true
            }
        );
    }

    #[test]
    fn session_backend_plan_suppresses_prod_warning_when_acknowledged() {
        let config = SessionConfig {
            allow_memory_in_production: true,
            ..SessionConfig::default()
        };
        let plan = config.backend_plan(Some("prod")).unwrap();
        assert_eq!(
            plan,
            SessionBackendPlan::Memory {
                warn_in_production: false
            }
        );
    }

    #[test]
    fn session_backend_plan_requires_redis_url() {
        let config = SessionConfig {
            backend: SessionBackend::Redis,
            ..SessionConfig::default()
        };
        let error = config.backend_plan(None).unwrap_err();
        assert_eq!(error, SessionBackendConfigError::MissingRedisUrl);
    }

    #[tokio::test]
    async fn session_layer_sets_cookie_on_new_session() {
        use crate::state::AppState;
        async fn handler(session: Session) -> String {
            session.insert("visited", "true").await;
            "ok".to_owned()
        }

        let state = AppState::test_default();

        let app = Router::new()
            .route("/", get(handler))
            .layer(SessionLayer::new(
                MemoryStore::new(),
                SessionConfig::default(),
            ))
            .with_state(state);

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), http::StatusCode::OK);
        let set_cookie = response
            .headers()
            .get(SET_COOKIE)
            .expect("should set session cookie");
        let cookie_str = set_cookie.to_str().unwrap();
        assert!(cookie_str.contains("autumn.sid="));
    }

    fn test_state() -> crate::state::AppState {
        crate::state::AppState::test_default()
    }

    #[tokio::test]
    async fn session_layer_persists_data_across_requests() {
        async fn write_handler(session: Session) -> String {
            session.insert("user", "alice").await;
            "saved".to_owned()
        }

        async fn read_handler(session: Session) -> String {
            session.get("user").await.unwrap_or_default()
        }

        let store = MemoryStore::new();
        let config = SessionConfig::default();
        let state = test_state();

        let app = Router::new()
            .route("/write", get(write_handler))
            .route("/read", get(read_handler))
            .layer(SessionLayer::new(store, config))
            .with_state(state);

        let resp1 = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/write")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let cookie = resp1
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let session_cookie = cookie.split(';').next().unwrap();

        let resp2 = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/read")
                    .header(COOKIE, session_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let body = axum::body::to_bytes(resp2.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(std::str::from_utf8(&body).unwrap(), "alice");
    }

    #[tokio::test]
    async fn session_destroy_expires_cookie() {
        async fn handler(session: Session) -> String {
            session.destroy().await;
            "destroyed".to_owned()
        }

        let state = test_state();

        let store = MemoryStore::new();
        store
            .save(
                &"existing-id".into(),
                HashMap::from([("k".into(), "v".into())]),
            )
            .await
            .unwrap();

        let app = Router::new()
            .route("/", get(handler))
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/")
                    .header(COOKIE, "autumn.sid=existing-id")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(cookie.contains("Max-Age=0"), "cookie should be expired");

        assert!(store.load(&"existing-id".into()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn session_layer_returns_503_when_store_load_fails() {
        let state = test_state();

        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(SessionLayer::new(
                FailingStore {
                    fail_on_load: true,
                    fail_on_save: false,
                    fail_on_destroy: false,
                },
                SessionConfig::default(),
            ))
            .with_state(state);

        let response = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/")
                    .header(COOKIE, "autumn.sid=existing-id")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn session_layer_returns_503_when_store_save_fails() {
        let state = test_state();

        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    session.insert("user", "alice").await;
                    "ok"
                }),
            )
            .layer(SessionLayer::new(
                FailingStore {
                    fail_on_load: false,
                    fail_on_save: true,
                    fail_on_destroy: false,
                },
                SessionConfig::default(),
            ))
            .with_state(state);

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn deadline_cancelled_response_skips_partial_session_save() {
        let state = test_state();
        let store = MemoryStore::new();
        store
            .save(&"existing-id".into(), HashMap::new())
            .await
            .expect("seed save");

        // Stands in for the request-timeout layer, which sits inside the session layer and marks
        // its 503 with `RequestDeadlineCancelled`.
        let timeout_layer = axum::middleware::from_fn(
            |req: HttpRequest<Body>, next: axum::middleware::Next| async move {
                tokio::time::timeout(std::time::Duration::from_millis(50), next.run(req))
                    .await
                    .unwrap_or_else(|_| {
                        let mut resp = StatusCode::SERVICE_UNAVAILABLE.into_response();
                        resp.extensions_mut()
                            .insert(crate::router::RequestDeadlineCancelled);
                        resp
                    })
            },
        );

        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    session.insert("user", "alice").await;
                    // Outlasts the 50ms deadline, so the handler is cancelled mid-way.
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    "ok"
                }),
            )
            .layer(timeout_layer)
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/")
                    .header(COOKIE, "autumn.sid=existing-id")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let saved = store
            .load(&"existing-id".into())
            .await
            .expect("load")
            .expect("session still present");
        assert!(
            !saved.contains_key("user"),
            "a deadline-cancelled request must not persist partial session changes"
        );
        assert!(
            response.headers().get(SET_COOKIE).is_none(),
            "no Set-Cookie should be written when the partial save is skipped"
        );
    }

    #[tokio::test]
    async fn a_handler_returning_a_deadline_stop_skips_partial_session_save() {
        let state = test_state();
        let store = MemoryStore::new();
        store
            .save(&"existing-id".into(), HashMap::new())
            .await
            .expect("seed save");

        // The handler changes the session, then returns the error of a call
        // the request deadline stopped (issue #3058).
        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    session.insert("user", "alice").await;
                    Err::<&str, crate::AutumnError>(crate::deadline::DeadlineExceeded.into())
                }),
            )
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()))
            .with_state(state);

        let response = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/")
                    .header(COOKIE, "autumn.sid=existing-id")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        let saved = store
            .load(&"existing-id".into())
            .await
            .expect("load")
            .expect("session still present");
        assert!(!saved.contains_key("user"), "no partial session save");
        assert!(response.headers().get(SET_COOKIE).is_none());
    }

    // ── Requests without a cookie (issue #2830) ───────────────────────────
    //
    // These requests load no session, so the layer calls the inner service at once. The tests
    // check that the persistence rules still hold on that path.

    #[tokio::test]
    async fn no_cookie_clean_session_sets_no_cookie_and_saves_nothing() {
        let store = MemoryStore::new();
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()));

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(SET_COOKIE).is_none());
        assert!(store.sessions.read().await.is_empty(), "nothing saved");
    }

    #[tokio::test]
    async fn no_cookie_dirty_session_is_saved_with_a_cookie() {
        let store = MemoryStore::new();
        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    session.insert("user", "alice").await;
                    session.id().await.into_string()
                }),
            )
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()));

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .expect("a dirty session sets a cookie")
            .to_str()
            .unwrap()
            .to_owned();
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let id = String::from_utf8(body.to_vec()).unwrap();
        assert!(cookie.starts_with(&format!("autumn.sid={id};")));
        let saved = store
            .load(&SessionId::from(id.as_str()))
            .await
            .unwrap()
            .expect("session saved");
        assert_eq!(saved.get("user").map(String::as_str), Some("alice"));
    }

    #[tokio::test]
    async fn no_cookie_rotated_session_sets_the_rotated_id() {
        let store = MemoryStore::new();
        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    let before = session.id().await;
                    session.rotate_id().await;
                    session.insert("user", "alice").await;
                    format!("{} {}", before.as_str(), session.id().await.as_str())
                }),
            )
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()));

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        let (before, after) = body.split_once(' ').unwrap();
        assert_ne!(before, after);
        assert!(cookie.starts_with(&format!("autumn.sid={after};")));
        assert!(store.load(&after.into()).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn no_cookie_destroyed_session_expires_the_cookie() {
        let store = MemoryStore::new();
        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    session.insert("user", "alice").await;
                    session.destroy().await;
                    "ok"
                }),
            )
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()));

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(cookie.contains("Max-Age=0"), "cookie should be expired");
        assert!(store.sessions.read().await.is_empty(), "nothing saved");
    }

    #[tokio::test]
    async fn no_cookie_deadline_cancelled_response_skips_the_save() {
        let store = MemoryStore::new();
        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    session.insert("user", "alice").await;
                    let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
                    response
                        .extensions_mut()
                        .insert(crate::router::RequestDeadlineCancelled);
                    response
                }),
            )
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()));

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(response.headers().get(SET_COOKIE).is_none());
        assert!(store.sessions.read().await.is_empty(), "nothing saved");
    }

    /// A task that still holds the session lock must not make the layer
    /// treat the session as clean. The layer waits for the lock, then saves.
    #[tokio::test]
    async fn no_cookie_session_locked_by_a_task_is_saved_after_the_lock() {
        let store = MemoryStore::new();
        let app = Router::new()
            .route(
                "/",
                get(|session: Session| async move {
                    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
                    tokio::spawn(async move {
                        let mut guard = session.inner.write().await;
                        locked_tx.send(()).unwrap();
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        guard.data.insert("user".to_owned(), "alice".to_owned());
                        guard.dirty = true;
                    });
                    locked_rx.await.unwrap();
                    "ok"
                }),
            )
            .layer(SessionLayer::new(store.clone(), SessionConfig::default()));

        let response = app
            .oneshot(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert!(
            response.headers().get(SET_COOKIE).is_some(),
            "the change made under the lock is saved"
        );
        let saved: Vec<_> = store.sessions.read().await.values().cloned().collect();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].get("user").map(String::as_str), Some("alice"));
    }

    #[tokio::test]
    async fn no_cookie_inner_error_passes_through_without_a_save() {
        let store = MemoryStore::new();
        let mut svc = SessionLayer::new(store.clone(), SessionConfig::default()).layer(
            tower::service_fn(|req: Request| async move {
                let session = req.extensions().get::<Session>().unwrap().clone();
                session.insert("user", "alice").await;
                Err::<Response, &'static str>("inner failed")
            }),
        );

        let result = svc
            .ready()
            .await
            .unwrap()
            .call(HttpRequest::builder().uri("/").body(Body::empty()).unwrap())
            .await;

        assert_eq!(result.err(), Some("inner failed"));
        assert!(store.sessions.read().await.is_empty(), "nothing saved");
    }

    // ── Signed session cookies ─────────────────────────────────────────────

    #[tokio::test]
    async fn session_cookie_is_signed_when_signing_keys_set() {
        use crate::security::config::{SigningSecretConfig, resolve_signing_keys};
        use std::sync::Arc;

        let config = SigningSecretConfig {
            secret: Some("k".repeat(32)),
            previous_secrets: vec![],
        };
        let keys = Arc::new(resolve_signing_keys(&config));

        let app = Router::new()
            .route(
                "/",
                get(|s: Session| async move {
                    s.insert("k", "v").await;
                    "ok"
                }),
            )
            .layer(
                SessionLayer::new(MemoryStore::new(), SessionConfig::default())
                    .with_signing_keys(keys),
            );

        let req = HttpRequest::builder().uri("/").body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();

        let set_cookie = resp
            .headers()
            .get("set-cookie")
            .expect("should set cookie")
            .to_str()
            .unwrap();
        let cookie_value = set_cookie
            .split('=')
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .trim();

        assert!(
            cookie_value.contains('.'),
            "signed session cookie must be {{id}}.{{hmac}}, got: {cookie_value}"
        );
        let (id_part, sig_part) = cookie_value.split_once('.').unwrap();
        assert!(!id_part.is_empty());
        assert_eq!(sig_part.len(), 64, "HMAC-SHA256 hex must be 64 chars");
    }

    #[tokio::test]
    async fn session_layer_rejects_tampered_cookie() {
        use crate::security::config::{SigningSecretConfig, resolve_signing_keys};
        use std::sync::Arc;

        let keys = Arc::new(resolve_signing_keys(&SigningSecretConfig {
            secret: Some("k".repeat(32)),
            previous_secrets: vec![],
        }));

        let store = MemoryStore::new();
        let session_id = Uuid::new_v4().to_string();
        let mut data = HashMap::new();
        data.insert("user".to_owned(), "alice".to_owned());
        store
            .save(&SessionId::from(session_id.as_str()), data)
            .await
            .unwrap();

        let app = Router::new()
            .route(
                "/",
                get(|s: Session| async move {
                    s.get("user").await.unwrap_or_else(|| "none".to_owned())
                }),
            )
            .layer(SessionLayer::new(store, SessionConfig::default()).with_signing_keys(keys));

        // Valid UUID but bad 64-char hex HMAC
        let bad_sig = "0".repeat(64);
        let bad_cookie = format!("autumn.sid={session_id}.{bad_sig}");
        let req = HttpRequest::builder()
            .uri("/")
            .header("cookie", bad_cookie)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 64).await.unwrap();
        assert_eq!(&body[..], b"none", "tampered cookie must not load session");
    }

    #[tokio::test]
    async fn session_layer_accepts_previous_key_signed_cookie() {
        use crate::security::config::{
            ResolvedSigningKeys, SigningSecretConfig, resolve_signing_keys,
        };
        use std::sync::Arc;

        let old_secret = "old-key".repeat(5); // 35 bytes
        let old_keys = resolve_signing_keys(&SigningSecretConfig {
            secret: Some(old_secret.clone()),
            previous_secrets: vec![],
        });

        let session_id = Uuid::new_v4().to_string();
        let old_sig = old_keys.sign(session_id.as_bytes());
        let signed_value = format!("{session_id}.{old_sig}");

        let new_keys = Arc::new(ResolvedSigningKeys::new(
            "new-key".repeat(5).into_bytes(),
            vec![old_secret.into_bytes()],
        ));

        let store = MemoryStore::new();
        let mut data = HashMap::new();
        data.insert("user".to_owned(), "bob".to_owned());
        store
            .save(&SessionId::from(session_id.as_str()), data)
            .await
            .unwrap();

        let app = Router::new()
            .route(
                "/",
                get(|s: Session| async move {
                    s.get("user").await.unwrap_or_else(|| "none".to_owned())
                }),
            )
            .layer(SessionLayer::new(store, SessionConfig::default()).with_signing_keys(new_keys));

        let req = HttpRequest::builder()
            .uri("/")
            .header("cookie", format!("autumn.sid={signed_value}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 64).await.unwrap();
        assert_eq!(
            &body[..],
            b"bob",
            "previous-key-signed cookie must load session"
        );
    }

    // ── Rotation hooks (issue #2347) ──

    type RotationLog = Arc<std::sync::Mutex<Vec<(String, String)>>>;

    fn rotation_log() -> (SessionRotationHooks, RotationLog) {
        let hooks = SessionRotationHooks::default();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        hooks.register(move |rotation| {
            let sink = Arc::clone(&sink);
            async move {
                sink.lock()
                    .unwrap()
                    .push((rotation.old_id.into_string(), rotation.new_id.into_string()));
                Ok(())
            }
        });
        (hooks, log)
    }

    async fn rotation_app(hooks: SessionRotationHooks, store: MemoryStore) -> (Router, String) {
        async fn seed(session: Session) -> String {
            session.insert("k", "v").await;
            session.id().await.into_string()
        }
        async fn rotate(session: Session) -> String {
            session.rotate_id().await;
            session.rotate_id().await;
            session.id().await.into_string()
        }
        async fn destroy(session: Session) -> &'static str {
            session.rotate_id().await;
            session.destroy().await;
            "gone"
        }
        let app = Router::new()
            .route("/seed", get(seed))
            .route("/rotate", get(rotate))
            .route("/destroy", get(destroy))
            .route("/noop", get(|| async { "ok" }))
            .layer(SessionLayer::new(store, SessionConfig::default()).with_rotation_hooks(hooks))
            .with_state(test_state());
        let response = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/seed")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        (app, cookie.split(';').next().unwrap().to_owned())
    }

    async fn hit(app: &Router, uri: &str, cookie: &str) -> Response {
        app.clone()
            .oneshot(
                HttpRequest::builder()
                    .uri(uri)
                    .header(COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn rotation_hook_gets_the_net_old_and_new_id_once() {
        let (hooks, log) = rotation_log();
        let (app, cookie) = rotation_app(hooks, MemoryStore::new()).await;
        let old_id = cookie.trim_start_matches("autumn.sid=").to_owned();

        let response = hit(&app, "/rotate", &cookie).await;
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let new_id = String::from_utf8(body.to_vec()).unwrap();

        let seen = log.lock().unwrap().clone();
        assert_eq!(seen, vec![(old_id, new_id)], "two rotations, one net hop");
    }

    #[tokio::test]
    async fn rotation_event_lists_every_earlier_id() {
        let hooks = SessionRotationHooks::default();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        hooks.register(move |rotation| {
            let sink = Arc::clone(&sink);
            async move {
                sink.lock().unwrap().push(rotation);
                Ok(())
            }
        });
        let (app, cookie) = rotation_app(hooks, MemoryStore::new()).await;
        let old_id = cookie.trim_start_matches("autumn.sid=").to_owned();

        hit(&app, "/rotate", &cookie).await;

        let events = seen.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.earlier_ids.len(), 2, "the start id and one hop");
        assert_eq!(event.earlier_ids[0], old_id);
        assert_ne!(event.earlier_ids[1], event.new_id);
    }

    #[tokio::test]
    async fn rotation_hook_is_silent_without_a_rotation() {
        let (hooks, log) = rotation_log();
        let (app, cookie) = rotation_app(hooks, MemoryStore::new()).await;
        hit(&app, "/noop", &cookie).await;
        assert!(log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rotation_hook_is_silent_for_a_session_with_no_cookie() {
        let (hooks, log) = rotation_log();
        let (app, _) = rotation_app(hooks, MemoryStore::new()).await;
        let response = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/rotate")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), http::StatusCode::OK);
        assert!(log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rotation_hook_is_silent_when_the_session_is_destroyed() {
        let (hooks, log) = rotation_log();
        let (app, cookie) = rotation_app(hooks, MemoryStore::new()).await;
        hit(&app, "/destroy", &cookie).await;
        assert!(log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rotation_hook_runs_after_the_new_session_is_saved() {
        let store = MemoryStore::new();
        let hooks = SessionRotationHooks::default();
        let check = store.clone();
        let saw_new = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&saw_new);
        hooks.register(move |rotation| {
            let check = check.clone();
            let flag = Arc::clone(&flag);
            async move {
                let saved = check.load(&rotation.new_id).await.unwrap().is_some();
                let gone = check.load(&rotation.old_id).await.unwrap().is_none();
                flag.store(saved && gone, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        });
        let (app, cookie) = rotation_app(hooks, store).await;
        hit(&app, "/rotate", &cookie).await;
        assert!(saw_new.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_failing_rotation_hook_does_not_fail_the_response() {
        let hooks = SessionRotationHooks::default();
        hooks.register(|_| async { Err("db down".into()) });
        let ran_after = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&ran_after);
        hooks.register(move |_| {
            let flag = Arc::clone(&flag);
            async move {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        });
        let (app, cookie) = rotation_app(hooks, MemoryStore::new()).await;
        let response = hit(&app, "/rotate", &cookie).await;
        assert_eq!(response.status(), http::StatusCode::OK);
        assert!(response.headers().get(SET_COOKIE).is_some());
        assert!(
            ran_after.load(std::sync::atomic::Ordering::SeqCst),
            "a later hook still runs after an earlier one fails"
        );
    }

    // ── Cookie parsing without a copy ──

    /// The parser as it was when it copied every match: the reference the
    /// borrowing parser must agree with.
    fn get_cookie_copying_reference(headers: &http::HeaderMap, name: &str) -> Option<String> {
        let mut found_token = None;
        for cookie_header in headers.get_all(COOKIE) {
            let Ok(cookie_str) = cookie_header.to_str() else {
                continue;
            };
            for pair in cookie_str.split(';') {
                let pair = pair.trim();
                let Some((k, v)) = pair.split_once('=') else {
                    continue;
                };
                if k.trim() != name {
                    continue;
                }
                if found_token.is_some() {
                    return None;
                }
                found_token = Some(v.trim().to_owned());
            }
        }
        found_token
    }

    /// Signed-cookie verification on top of the copying parser.
    fn verified_session_id_copying_reference(
        headers: &http::HeaderMap,
        cookie_name: &str,
        signing_keys: &crate::security::config::ResolvedSigningKeys,
    ) -> Option<String> {
        let raw = get_cookie_copying_reference(headers, cookie_name)?;
        let (id, signature) = raw.split_once('.')?;
        signing_keys
            .verify(id.as_bytes(), signature)
            .then(|| id.to_owned())
    }

    fn cookie_test_keys() -> crate::security::config::ResolvedSigningKeys {
        crate::security::config::ResolvedSigningKeys::new(
            b"current-signing-key-current-signing-key".to_vec(),
            vec![b"previous-signing-key-previous-signing-key".to_vec()],
        )
    }

    /// Pieces of a `Cookie` header. Joined at random they give matching and
    /// near-matching names, repeated names, empty values, stray separators,
    /// padding, validly and invalidly signed values, and bytes outside
    /// visible ASCII (which make the whole header unreadable as a string).
    fn cookie_header_piece() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let keys = cookie_test_keys();
        let signed_current = format!("abc.{}", keys.sign(b"abc"));
        let signed_previous = {
            let previous = crate::security::config::ResolvedSigningKeys::new(
                b"previous-signing-key-previous-signing-key".to_vec(),
                Vec::new(),
            );
            format!("abc.{}", previous.sign(b"abc"))
        };
        prop_oneof![
            Just("autumn.sid".to_owned()),
            Just("autumn.sidx".to_owned()),
            Just("other".to_owned()),
            Just(";".to_owned()),
            Just("=".to_owned()),
            Just(".".to_owned()),
            Just(" ".to_owned()),
            Just("\t".to_owned()),
            Just("\u{e9}".to_owned()),
            Just(signed_current),
            Just(signed_previous),
            "[a-f0-9-]{1,12}",
        ]
    }

    fn cookie_headers() -> impl proptest::strategy::Strategy<Value = http::HeaderMap> {
        use proptest::prelude::*;
        proptest::collection::vec(
            proptest::collection::vec(cookie_header_piece(), 0..10),
            0..3,
        )
        .prop_map(|header_values| {
            let mut headers = http::HeaderMap::new();
            for pieces in header_values {
                if let Ok(value) = http::HeaderValue::from_bytes(pieces.concat().as_bytes()) {
                    headers.append(COOKIE, value);
                }
            }
            headers
        })
    }

    proptest::proptest! {
        /// The borrowing parser finds the same value as the copying one, for
        /// every name the layer could be configured with.
        #[test]
        fn cookie_value_matches_the_copying_parser(headers in cookie_headers()) {
            for name in ["autumn.sid", "other", "missing", ""] {
                let expected = get_cookie_copying_reference(&headers, name);
                proptest::prop_assert_eq!(
                    cookie_value(&headers, name).map(str::to_owned),
                    expected.clone()
                );
                proptest::prop_assert_eq!(get_cookie(&headers, name), expected);
            }
        }

        /// Verifying a borrowed cookie accepts and rejects exactly what
        /// verifying a copy of it does, with and without signing keys.
        #[test]
        fn session_id_from_headers_matches_the_copying_parser(headers in cookie_headers()) {
            let keys = cookie_test_keys();
            proptest::prop_assert_eq!(
                verified_session_id(&headers, "autumn.sid", &keys),
                verified_session_id_copying_reference(&headers, "autumn.sid", &keys)
            );
            proptest::prop_assert_eq!(
                session_id_from_headers(&headers, "autumn.sid", Some(&keys)),
                verified_session_id_copying_reference(&headers, "autumn.sid", &keys)
            );
            proptest::prop_assert_eq!(
                session_id_from_headers(&headers, "autumn.sid", None),
                get_cookie_copying_reference(&headers, "autumn.sid")
            );
        }
    }

    #[test]
    fn verified_session_id_accepts_current_and_previous_keys_only() {
        let keys = cookie_test_keys();
        let previous = crate::security::config::ResolvedSigningKeys::new(
            b"previous-signing-key-previous-signing-key".to_vec(),
            Vec::new(),
        );
        let cookie = |value: String| {
            let mut headers = http::HeaderMap::new();
            headers.insert(
                COOKIE,
                format!("a=b;  autumn.sid = {value} ").parse().unwrap(),
            );
            headers
        };

        for signature in [keys.sign(b"sid-1"), previous.sign(b"sid-1")] {
            assert_eq!(
                verified_session_id(&cookie(format!("sid-1.{signature}")), "autumn.sid", &keys),
                Some("sid-1".to_owned())
            );
        }
        let tampered = format!("sid-2.{}", keys.sign(b"sid-1"));
        assert_eq!(
            verified_session_id(&cookie(tampered), "autumn.sid", &keys),
            None
        );
        assert_eq!(
            verified_session_id(&cookie("sid-1".to_owned()), "autumn.sid", &keys),
            None,
            "an unsigned value has no signature to verify"
        );
    }

    #[test]
    fn cookie_value_borrows_from_the_header() {
        let mut headers = http::HeaderMap::new();
        headers.insert(COOKIE, "other=xyz;  autumn.sid = abc123 ".parse().unwrap());

        let value = cookie_value(&headers, "autumn.sid").expect("cookie present");

        assert_eq!(value, "abc123");
        let header = headers.get(COOKIE).unwrap().as_bytes().as_ptr_range();
        let found = value.as_bytes().as_ptr_range();
        assert!(
            header.start <= found.start && found.end <= header.end,
            "the value is a slice of the header, not a copy of it"
        );
    }

    // ── Session ids rendered on demand ──

    proptest::proptest! {
        /// A minted id renders to the text `Uuid`'s `Display` gives, by every
        /// route the layer reads it.
        #[test]
        fn minted_session_id_renders_as_uuid_display(bits in proptest::prelude::any::<u128>()) {
            let uuid = Uuid::from_u128(bits);
            let expected = uuid.to_string();
            let id = HeldId::Minted(uuid);
            let mut buffer = [0; HeldId::MINTED_LEN];
            proptest::prop_assert_eq!(id.as_str(&mut buffer), expected.as_str());
            proptest::prop_assert_eq!(&id.to_text(), &expected);
            proptest::prop_assert_eq!(format!("{id:?}"), "SessionId(<redacted>)");
            proptest::prop_assert_eq!(&id.to_id(), expected.as_str());
            proptest::prop_assert_eq!(&id.into_text(), &expected);
        }

        /// An id that arrived as text is handed back unchanged.
        #[test]
        fn text_session_id_is_handed_back_unchanged(text in proptest::prelude::any::<String>()) {
            let id = HeldId::Text(text.clone());
            let mut buffer = [0; HeldId::MINTED_LEN];
            proptest::prop_assert_eq!(id.as_str(&mut buffer), text.as_str());
            proptest::prop_assert_eq!(&id.to_text(), &text);
            proptest::prop_assert_eq!(format!("{id:?}"), "SessionId(<redacted>)");
            proptest::prop_assert_eq!(&id.to_id(), text.as_str());
            proptest::prop_assert_eq!(&id.into_text(), &text);
        }
    }

    type SeenSession = Arc<std::sync::Mutex<Option<Session>>>;

    /// A service that keeps the request's session. `/id` answers with the
    /// session id, `/insert` writes a value, `/destroy` destroys the session.
    fn session_keeper() -> (
        tower::util::BoxCloneService<Request, Response, std::convert::Infallible>,
        SeenSession,
    ) {
        let seen = SeenSession::default();
        let slot = Arc::clone(&seen);
        let service = tower::service_fn(move |req: Request| {
            let slot = Arc::clone(&slot);
            async move {
                let session = req
                    .extensions()
                    .get::<Session>()
                    .cloned()
                    .expect("session layer installed");
                *slot.lock().unwrap() = Some(session.clone());
                let mut body = String::new();
                match req.uri().path() {
                    "/id" => body = session.id().await.into_string(),
                    "/insert" => session.insert("k", "v").await,
                    "/destroy" => session.destroy().await,
                    _ => {}
                }
                Ok(Response::new(Body::from(body)))
            }
        });
        (tower::util::BoxCloneService::new(service), seen)
    }

    fn request(uri: &str, cookie: Option<&str>) -> Request {
        let mut request = HttpRequest::builder().uri(uri);
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        request.body(Body::empty()).unwrap()
    }

    async fn body_text(response: Response) -> String {
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_minted_id_stays_a_uuid_until_it_is_read() {
        let (keeper, seen) = session_keeper();
        let service = SessionLayer::new(MemoryStore::new(), SessionConfig::default()).layer(keeper);

        for cookie in [None, Some("autumn.sid=no-such-session")] {
            service.clone().oneshot(request("/", cookie)).await.unwrap();
            let session = seen.lock().unwrap().take().expect("handler ran");
            assert!(
                matches!(session.inner.read().await.id, HeldId::Minted(_)),
                "no text is rendered for an id nothing read (cookie: {cookie:?})"
            );
        }
    }

    #[tokio::test]
    async fn a_loaded_session_keeps_the_cookie_id_as_text() {
        let store = MemoryStore::new();
        store.save(&"sid-1".into(), HashMap::new()).await.unwrap();
        let (keeper, seen) = session_keeper();
        let service = SessionLayer::new(store, SessionConfig::default()).layer(keeper);

        let response = service
            .oneshot(request("/id", Some("autumn.sid=sid-1")))
            .await
            .unwrap();

        assert_eq!(body_text(response).await, "sid-1");
        let session = seen.lock().unwrap().take().expect("handler ran");
        assert!(matches!(
            &session.inner.read().await.id,
            HeldId::Text(id) if id == "sid-1"
        ));
    }

    /// One id is drawn for each request without a stored session, read or
    /// not, and a read gives that draw as `Uuid`'s `Display` renders it. A
    /// seeded run therefore sees the same ids in the same order.
    #[tokio::test]
    async fn each_request_without_a_stored_session_draws_one_id() {
        let seed = 0x5e55_1017;
        let expected = crate::entropy::SeededEntropy::shared(seed);
        let (keeper, _seen) = session_keeper();
        let service = SessionLayer::new(MemoryStore::new(), SessionConfig::default())
            .with_entropy(crate::entropy::SeededEntropy::shared(seed))
            .layer(keeper);

        for (uri, cookie) in [
            ("/", None),
            ("/id", None),
            ("/", Some("autumn.sid=no-such-session")),
            ("/id", Some("autumn.sid=no-such-session")),
            ("/id", None),
        ] {
            let drawn = expected.uuid_v4().to_string();
            let response = service.clone().oneshot(request(uri, cookie)).await.unwrap();
            if uri == "/id" {
                assert_eq!(body_text(response).await, drawn);
            }
        }
    }

    #[tokio::test]
    async fn a_minted_id_is_saved_and_sent_as_its_uuid_text() {
        let seed = 7;
        let expected = crate::entropy::SeededEntropy::shared(seed)
            .uuid_v4()
            .to_string();
        let store = MemoryStore::new();
        let (keeper, _seen) = session_keeper();
        let service = SessionLayer::new(store.clone(), SessionConfig::default())
            .with_entropy(crate::entropy::SeededEntropy::shared(seed))
            .layer(keeper);

        let response = service.oneshot(request("/insert", None)).await.unwrap();

        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            cookie.starts_with(&format!("autumn.sid={expected};")),
            "cookie carries the drawn id: {cookie}"
        );
        let saved = store
            .load(&SessionId::from(expected.as_str()))
            .await
            .unwrap()
            .expect("saved");
        assert_eq!(saved.get("k").map(String::as_str), Some("v"));
        assert_eq!(store.sessions.read().await.len(), 1);
    }

    /// Records the ids the layer asks the store to destroy.
    #[derive(Clone, Default)]
    struct DestroyLog {
        destroyed: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl SessionStore for DestroyLog {
        async fn load(
            &self,
            _id: &SessionId,
        ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
            Ok(None)
        }

        async fn save(
            &self,
            _id: &SessionId,
            _data: HashMap<String, String>,
        ) -> Result<(), SessionStoreError> {
            Ok(())
        }

        async fn destroy(&self, id: &SessionId) -> Result<(), SessionStoreError> {
            self.destroyed.lock().unwrap().push(id.as_str().to_owned());
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_destroyed_minted_session_is_destroyed_under_its_uuid_text() {
        let seed = 11;
        let expected = crate::entropy::SeededEntropy::shared(seed)
            .uuid_v4()
            .to_string();
        let store = DestroyLog::default();
        let (keeper, _seen) = session_keeper();
        let service = SessionLayer::new(store.clone(), SessionConfig::default())
            .with_entropy(crate::entropy::SeededEntropy::shared(seed))
            .layer(keeper);

        service.oneshot(request("/destroy", None)).await.unwrap();

        assert_eq!(*store.destroyed.lock().unwrap(), vec![expected]);
    }

    #[tokio::test]
    async fn rotating_a_minted_id_records_its_uuid_text() {
        let seed = 13;
        let minted = Uuid::from_u128(0x0123_4567_89ab_4def_8123_4567_89ab_cdef);
        let rotated = crate::entropy::SeededEntropy::shared(seed)
            .uuid_v4()
            .to_string();
        let session = Session::for_request(
            HeldId::Minted(minted),
            HashMap::new(),
            false,
            ScopeSource::Own,
            crate::entropy::SeededEntropy::shared(seed),
        );

        session.rotate_id().await;

        assert_eq!(session.id().await, rotated);
        assert_eq!(
            session.previous_id().await,
            Some(SessionId::from(minted.to_string()))
        );
        let inner = session.inner.read().await;
        assert_eq!(inner.old_id, Some(SessionId::from(minted.to_string())));
        assert_eq!(inner.prior_ids, vec![SessionId::from(minted.to_string())]);
        drop(inner);
    }

    /// The session's debug text redacts every id, since an id is a bearer
    /// secret, and leaves the idempotency scope out.
    #[tokio::test]
    async fn session_debug_text_redacts_the_id_and_shows_no_scope_source() {
        let session = Session::for_request(
            HeldId::Minted(Uuid::from_u128(1)),
            HashMap::new(),
            false,
            ScopeSource::StaleCookie("gone".to_owned()),
            Arc::new(crate::entropy::OsEntropy),
        );
        let inner = session.inner.read().await;
        assert_eq!(
            format!("{:?}", *inner),
            "SessionInner { id: SessionId(<redacted>), old_id: None, \
             prior_ids: [], data: {}, cookie_backed: false, dirty: false, destroyed: false }"
        );
        drop(inner);
    }

    // ── Idempotency scope carried by the session ──

    /// A rotated session keeps its earlier ids, and neither the session nor a
    /// rotation event prints any of them.
    #[tokio::test]
    async fn debug_text_never_shows_a_session_id_after_rotation() {
        let session = Session::new_for_test("secret-before".to_owned(), HashMap::new());
        session.rotate_id().await;
        let current = session.id().await;
        let text = format!("{session:?}");
        assert!(!text.contains("secret-before"), "{text}");
        assert!(!text.contains(current.as_str()), "{text}");

        let rotation = SessionRotation {
            old_id: "secret-old".into(),
            new_id: "secret-new".into(),
            earlier_ids: vec!["secret-old".into()],
        };
        let text = format!("{rotation:?}");
        assert!(!text.contains("secret-"), "{text}");
    }

    /// Answers with what the idempotency layer reads for the request: the
    /// session id of the scope, the stale cookie id, and how many extensions
    /// the request carries. `/rotate` rotates the session id first.
    async fn report_scope(req: Request) -> Result<Response, std::convert::Infallible> {
        let extensions = req.extensions().len();
        let session = req
            .extensions()
            .get::<Session>()
            .cloned()
            .expect("session layer installed");
        if req.uri().path() == "/rotate" {
            session.rotate_id().await;
        }
        let body = format!(
            "{:?} {:?} {extensions}",
            session.idempotency_session_id().await,
            session.idempotency_stale_cookie_id().await,
        );
        Ok(Response::new(Body::from(body)))
    }

    async fn store_with(ids: &[&str]) -> MemoryStore {
        let store = MemoryStore::new();
        for id in ids {
            store.save(&(*id).into(), HashMap::new()).await.unwrap();
        }
        store
    }

    #[tokio::test]
    async fn the_scope_follows_what_the_request_cookie_resolved_to() {
        let service = SessionLayer::new(store_with(&["sid-1"]).await, SessionConfig::default())
            .layer(tower::service_fn(report_scope));

        for (uri, cookie, expected) in [
            ("/", Some("autumn.sid=sid-1"), r#"Some("sid-1") None 1"#),
            // A rotation keeps the scope of the cookie the request presented.
            (
                "/rotate",
                Some("autumn.sid=sid-1"),
                r#"Some("sid-1") None 1"#,
            ),
            ("/", Some("autumn.sid=gone"), r#"None Some("gone") 1"#),
            ("/rotate", Some("autumn.sid=gone"), r#"None Some("gone") 1"#),
            ("/", None, "None None 1"),
            ("/rotate", None, "None None 1"),
        ] {
            let response = service.clone().oneshot(request(uri, cookie)).await.unwrap();
            assert_eq!(body_text(response).await, expected, "{uri} {cookie:?}");
        }
    }

    #[tokio::test]
    async fn a_signed_cookie_scopes_by_the_verified_id() {
        let keys = Arc::new(cookie_test_keys());
        let signed = format!("autumn.sid=sid-1.{}", keys.sign(b"sid-1"));
        let stale = format!("autumn.sid=gone.{}", keys.sign(b"gone"));
        let service = SessionLayer::new(store_with(&["sid-1"]).await, SessionConfig::default())
            .with_signing_keys(keys)
            .layer(tower::service_fn(report_scope));

        for (cookie, expected) in [
            (signed.as_str(), r#"Some("sid-1") None 1"#),
            (stale.as_str(), r#"None Some("gone") 1"#),
            // An unsigned cookie is no cookie.
            ("autumn.sid=sid-1", "None None 1"),
        ] {
            let response = service
                .clone()
                .oneshot(request("/", Some(cookie)))
                .await
                .unwrap();
            assert_eq!(body_text(response).await, expected, "{cookie}");
        }
    }

    #[tokio::test]
    async fn a_hand_built_session_scopes_by_the_id_it_has_now() {
        let cookie_backed = Session::new_for_test("hand".to_owned(), HashMap::new());
        assert_eq!(
            cookie_backed.idempotency_session_id().await,
            Some("hand".to_owned())
        );
        cookie_backed.rotate_id().await;
        assert_eq!(
            cookie_backed.idempotency_session_id().await,
            Some(cookie_backed.id().await.into_string()),
            "no cookie lookup fixed the scope, so it is the current id"
        );
        assert_eq!(cookie_backed.idempotency_stale_cookie_id().await, None);

        let fresh = Session::new_for_test_without_cookie("fresh".to_owned(), HashMap::new());
        assert_eq!(fresh.idempotency_session_id().await, None);
        fresh.rotate_id().await;
        assert_eq!(fresh.idempotency_session_id().await, None);
        assert_eq!(fresh.idempotency_stale_cookie_id().await, None);
    }

    /// One layer's cookie on a request through nested session layers.
    #[derive(Clone, Copy, Debug)]
    enum LayerCookie {
        Absent,
        Live,
        Gone,
    }

    /// What a request with the given cookie on each of three nested session
    /// layers (outermost first) reports, next to what it must report: the
    /// scope of the innermost layer that found its cookie on the request.
    /// The stores are new for each call, so a rotation in one call does not
    /// reach the next.
    async fn nested_scope(cookies: [LayerCookie; 3], uri: &str) -> (String, String) {
        let layer = |index: usize, store: MemoryStore| {
            SessionLayer::new(
                store,
                SessionConfig {
                    cookie_name: format!("l{index}.sid"),
                    ..SessionConfig::default()
                },
            )
        };
        let service = layer(0, store_with(&["live-0"]).await).layer(
            layer(1, store_with(&["live-1"]).await).layer(
                layer(2, store_with(&["live-2"]).await).layer(tower::service_fn(report_scope)),
            ),
        );

        let mut header = Vec::new();
        let mut expected = (None, None);
        for (index, cookie) in cookies.into_iter().enumerate() {
            match cookie {
                LayerCookie::Absent => {}
                LayerCookie::Live => {
                    header.push(format!("l{index}.sid=live-{index}"));
                    expected = (Some(format!("live-{index}")), None);
                }
                LayerCookie::Gone => {
                    header.push(format!("l{index}.sid=gone-{index}"));
                    expected = (None, Some(format!("gone-{index}")));
                }
            }
        }
        let header = (!header.is_empty()).then(|| header.join("; "));

        let response = service
            .oneshot(request(uri, header.as_deref()))
            .await
            .unwrap();
        (
            body_text(response).await,
            format!("{:?} {:?} 1", expected.0, expected.1),
        )
    }

    /// With session layers nested, the scope is the one of the innermost
    /// layer that found its cookie on the request, whatever the layers inside
    /// it did, and a rotation by the handler does not move it. Every
    /// combination over three layers is checked.
    #[tokio::test]
    async fn nested_session_layers_keep_the_innermost_cookie_scope() {
        let states = [LayerCookie::Absent, LayerCookie::Live, LayerCookie::Gone];
        for outer in states {
            for middle in states {
                for inner in states {
                    for uri in ["/", "/rotate"] {
                        let (seen, expected) = nested_scope([outer, middle, inner], uri).await;
                        assert_eq!(
                            seen, expected,
                            "{uri} outer={outer:?} middle={middle:?} inner={inner:?}"
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn a_layer_with_no_cookie_takes_no_scope_from_a_hand_built_session() {
        let service = SessionLayer::new(MemoryStore::new(), SessionConfig::default())
            .layer(tower::service_fn(report_scope));
        let mut req = request("/", None);
        req.extensions_mut()
            .insert(Session::new_for_test("hand".to_owned(), HashMap::new()));

        let response = service.oneshot(req).await.unwrap();

        assert_eq!(body_text(response).await, "None None 1");
    }
}
