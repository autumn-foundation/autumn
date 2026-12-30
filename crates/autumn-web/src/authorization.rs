//! Policy-based record-level authorization.
//!
//! Spring Security's role checks (`#[secured("admin")]`) answer
//! "are you allowed to call this *route*?" This module answers
//! "are you allowed to act on *this specific record*?" — the
//! question every multi-user CRUD app has to answer at every write
//! endpoint.
//!
//! The shape mirrors Pundit (Rails) and Bodyguard (Phoenix): one
//! [`Policy`] impl per resource, a [`Scope`] companion for list
//! queries, default-deny semantics, and an `#[authorize]` attribute
//! macro that wires the check declaratively.
//!
//! # Quick start
//!
//! ```rust,ignore
//! use autumn_web::authorization::{Policy, PolicyContext};
//! use autumn_web::AutumnResult;
//!
//! #[derive(Default)]
//! pub struct PostPolicy;
//!
//! impl Policy<Post> for PostPolicy {
//!     fn can_show<'a>(&'a self, _ctx: &'a PolicyContext, _post: &'a Post)
//!         -> autumn_web::authorization::BoxFuture<'a, bool>
//!     {
//!         Box::pin(async { true }) // posts are public
//!     }
//!
//!     fn can_update<'a>(&'a self, ctx: &'a PolicyContext, post: &'a Post)
//!         -> autumn_web::authorization::BoxFuture<'a, bool>
//!     {
//!         Box::pin(async move {
//!             ctx.has_role("admin")
//!                 || ctx.user_id_i64() == Some(post.author_id)
//!         })
//!     }
//!
//!     fn can_delete<'a>(&'a self, ctx: &'a PolicyContext, post: &'a Post)
//!         -> autumn_web::authorization::BoxFuture<'a, bool>
//!     {
//!         Box::pin(async move {
//!             ctx.has_role("admin")
//!                 || ctx.user_id_i64() == Some(post.author_id)
//!         })
//!     }
//! }
//! ```
//!
//! Register the policy on the app builder and reference it from
//! `#[repository(api = "/posts", policy = PostPolicy)]` to enforce
//! the same checks on auto-generated REST endpoints.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use http::StatusCode;

use crate::session::Session;

/// Provides the specific application state needed by the authorization subsystem.
///
/// This trait severs the dependency from the `authorization` module back to the
/// `state` module, breaking a circular dependency (`state` -> `authorization` -> `session` -> `state`).
pub trait ProvideAuthorizationState: Send + Sync {
    fn policy_registry(&self) -> &PolicyRegistry;
    fn auth_session_key(&self) -> &str;
    fn forbidden_response(&self) -> &ForbiddenResponse;

    #[cfg(feature = "db")]
    fn pool(
        &self,
    ) -> Option<&diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>;
}

/// Boxed future returned by [`Policy`] and [`Scope`] methods so the
/// traits remain object-safe (`dyn Policy<R>` works regardless of
/// rust edition).
pub type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

// ── PolicyContext ────────────────────────────────────────────────

/// Per-request context handed to every policy and scope check.
///
/// Carries the resolved [`Session`], the authenticated user id (when
/// present), the active role set, the [`PolicyRegistry`] (so
/// `Post::scope(&ctx)` can resolve a registered scope without
/// re-threading state), and a clone of the database pool so
/// policies can consult related rows. `Clone + Send + Sync` — flows
/// freely across `.await` points.
#[derive(Clone)]
pub struct PolicyContext {
    /// The full per-request [`Session`]. Read raw values via
    /// [`Session::get`] when a policy needs data beyond the
    /// canonical user-id and role keys.
    pub session: Session,

    /// The authenticated user id, if any. Mirrors the configured
    /// session auth key (default: `"user_id"`).
    pub user_id: Option<crate::auth::UserId>,

    /// Active role set for the current user. Empty when the user
    /// has no role or is anonymous.
    pub roles: Vec<String>,

    /// Scopes (token abilities) granted to the authenticating service
    /// token, e.g. `posts:read`, `posts:write`. Empty for session-only
    /// requests. Distinct from the record-level [`Scope`] trait: these
    /// are flat permission strings carried by a scoped API token.
    /// Surfaced via [`has_scope`](Self::has_scope) and friends.
    pub scopes: Vec<String>,

    /// Database connection pool, cloned from `AppState`. Policies
    /// that need to consult related rows (e.g. group membership)
    /// can borrow a connection here.
    #[cfg(feature = "db")]
    pub pool: Option<diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>,

    /// Registered [`Policy`] / [`Scope`] map, cloned from
    /// `AppState`. Lets the [`Scoped`] blanket trait resolve a
    /// registered scope from `&ctx` alone — the
    /// `Post::scope(&ctx).load(&mut db).await?` ergonomic the
    /// authorization guide documents.
    pub policy_registry: PolicyRegistry,
}

impl PolicyContext {
    /// Build a [`PolicyContext`] from a session alone.
    ///
    /// The resulting context has an empty [`PolicyRegistry`] and no
    /// pool — sufficient for hand-rolled policy unit tests that
    /// don't go through `AppState`. Production code paths construct
    /// a [`PolicyContext`] via [`from_request`](Self::from_request)
    /// instead.
    pub async fn from_session(session: &Session, auth_session_key: &str) -> Self {
        let user_id = crate::auth::UserId::from_session(session, auth_session_key).await;

        // Publish the session user as the ambient actor (#1383), so versioned writes on a
        // policy-gated route that has no `RequireAuth`/`#[secured]`/bearer token are attributed
        // to them instead of `SYSTEM_ACTOR`. This is only a fallback: an actor already in scope
        // (bearer token, `RequireAuth`, `with_actor`) wins. An empty request scope reads as `None`
        // (it does not fall back to the process default), so the seed still fires there.
        // `set_actor` is a no-op outside a request scope, so non-request callers are safe.
        //
        // Under impersonation (#1394) the impersonating operator is the actor.
        if crate::current::Current::actor().is_none()
            && let Some(user_id) = &user_id
        {
            crate::current::Current::set_actor(
                crate::auth::impersonation::audit_actor_id(session, user_id).await,
            );
        }

        let role = session.get("role").await;
        let roles = role.into_iter().collect();
        Self {
            session: session.clone(),
            user_id,
            roles,
            scopes: Vec::new(),
            #[cfg(feature = "db")]
            pool: None,
            policy_registry: PolicyRegistry::default(),
        }
    }

    /// Build a fully-populated [`PolicyContext`] from state +
    /// `Session`. Used by the `#[authorize]` macro and
    /// `#[repository(policy = ...)]`-generated handlers.
    pub async fn from_request(state: &impl ProvideAuthorizationState, session: &Session) -> Self {
        let mut ctx = Self::from_session(session, state.auth_session_key()).await;
        ctx.policy_registry = state.policy_registry().clone();
        #[cfg(feature = "db")]
        {
            if let Some(pool) = state.pool() {
                ctx.pool = Some(pool.clone());
            }
        }
        ctx
    }

    /// Returns `true` when the request has a resolved authenticated user.
    #[must_use]
    pub const fn is_authenticated(&self) -> bool {
        self.user_id.is_some()
    }

    /// Returns the user id parsed as an `i64`, when the session
    /// stored it as a numeric string. Convenient for the common
    /// case of `BIGSERIAL` primary keys.
    #[must_use]
    pub fn user_id_i64(&self) -> Option<i64> {
        self.user_id
            .as_ref()
            .and_then(|id| id.as_str().parse().ok())
    }

    /// Returns `true` when the active role set contains `role`.
    #[must_use]
    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|r| r == role)
    }

    /// Returns `true` when the active role set contains any of the
    /// supplied roles. Mirrors `#[secured("a", "b")]` semantics.
    #[must_use]
    pub fn has_any_role<I, S>(&self, candidates: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        candidates.into_iter().any(|c| self.has_role(c.as_ref()))
    }

    /// Returns `true` when the authenticating token granted `scope`.
    ///
    /// Mirrors [`has_role`](Self::has_role) for token abilities. Works for
    /// non-user principals: a pure service token with no roles still
    /// authorizes on its granted scopes.
    #[must_use]
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }

    /// Returns `true` when the token granted **any** of the supplied scopes.
    /// Mirrors [`has_any_role`](Self::has_any_role).
    #[must_use]
    pub fn has_any_scope<I, S>(&self, candidates: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        candidates.into_iter().any(|c| self.has_scope(c.as_ref()))
    }

    /// Returns `true` when the token granted **all** of the supplied scopes.
    /// An empty candidate set is vacuously `true`.
    #[must_use]
    pub fn has_all_scopes<I, S>(&self, candidates: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        candidates.into_iter().all(|c| self.has_scope(c.as_ref()))
    }

    /// Attach token scopes to the context. Used by the framework when
    /// authorizing a scoped-token request; tests and hand-written handlers
    /// can also call this to inject scopes by hand.
    #[must_use]
    pub fn with_scopes(mut self, scopes: Vec<String>) -> Self {
        self.scopes = scopes;
        self
    }

    /// The verified mTLS client identity of the connection this request arrived
    /// on (issue #1640), when one was presented and verified.
    ///
    /// Machine identity, alongside the session user and token scopes: an
    /// `#[authorize]` policy can decide on the calling *service*, not just the
    /// calling person. `None` for every request over a connection with no
    /// verified client certificate, and outside a request entirely.
    ///
    /// Read from the ambient request scope the HTTPS listener establishes
    /// rather than carried as a field, so `PolicyContext` keeps the shape user
    /// code constructs by hand. Like
    /// [`Current::actor`](crate::current::Current::actor), it is scoped to the
    /// task serving the request: a policy check moved onto a `tokio::spawn`ed
    /// task sees `None`. A test injects one with
    /// [`with_client_identity`](crate::tls::client_auth::with_client_identity).
    #[cfg(feature = "tls")]
    #[must_use]
    pub fn client_identity(
        &self,
    ) -> Option<std::sync::Arc<crate::tls::client_auth::ClientIdentity>> {
        crate::tls::client_auth::current_client_identity()
    }

    /// Whether the request arrived over a connection with a verified client
    /// certificate.
    #[cfg(feature = "tls")]
    #[must_use]
    pub fn has_client_identity(&self) -> bool {
        self.client_identity().is_some()
    }

    /// Whether the verified client certificate carries `san`, e.g.
    /// `ctx.client_has_san("URI:spiffe://acme/svc/orders")`. `false` when there
    /// is no verified identity.
    #[cfg(feature = "tls")]
    #[must_use]
    pub fn client_has_san(&self, san: &str) -> bool {
        self.client_identity().is_some_and(|id| id.has_san(san))
    }

    /// Build a fully-populated [`PolicyContext`] from `AppState` + `Session`,
    /// additionally threading the authenticating token's granted scopes (from
    /// the [`crate::auth::ApiTokenScopes`] request extension) into the context.
    ///
    /// Use this from hand-written handlers that authorize a service principal on
    /// scopes: extract `Option<Extension<ApiTokenScopes>>` and pass it through.
    pub async fn from_request_parts(
        state: &crate::AppState,
        session: &Session,
        scopes: Option<&crate::auth::ApiTokenScopes>,
    ) -> Self {
        let ctx = Self::from_request(state, session).await;
        match scopes {
            Some(s) => ctx.with_scopes(s.0.clone()),
            None => ctx,
        }
    }

    /// Attach a database pool to the context. Used by the framework
    /// when constructing the context inside extractors; tests can
    /// also call this to inject a pool by hand.
    #[cfg(feature = "db")]
    #[must_use]
    pub fn with_pool(
        mut self,
        pool: diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>,
    ) -> Self {
        self.pool = Some(pool);
        self
    }
}

// ── Policy trait ────────────────────────────────────────────────

/// Record-level authorization policy for a resource.
///
/// All four built-in actions (`can_show`, `can_create`,
/// `can_update`, `can_delete`) default to **denied**, which makes
/// opting into a policy safe-by-default: a freshly-introduced
/// policy with no overrides forbids every action until the
/// developer explicitly allows one.
///
/// [`Policy::can_update_payload`] is a second, optional check on the new
/// values of an update. It allows by default, and runs only after the
/// `"update"` action is allowed.
///
/// # Object safety
///
/// Every method returns a [`BoxFuture`] so `dyn Policy<R>` is
/// usable behind an `Arc`. Tests can swap implementations via
/// `AppBuilder::policy::<R, P>(P::default())`.
///
/// # Custom verbs
///
/// Use [`Policy::can`] for verbs that are not one of the four
/// built-ins (e.g. `"publish"`, `"feature"`, `"archive"`). The
/// default impl dispatches the four built-ins and returns `false`
/// for unknown verbs.
pub trait Policy<R: Send + Sync + 'static>: Send + Sync + 'static {
    /// Decide whether the current user may *show* the resource.
    fn can_show<'a>(&'a self, _ctx: &'a PolicyContext, _resource: &'a R) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    /// Decide whether the current user may *create* a resource of
    /// this type.
    ///
    /// `can_create` receives request context only. Policies that need
    /// the proposed JSON payload before insert can override
    /// [`Policy::can_create_payload`].
    fn can_create<'a>(&'a self, _ctx: &'a PolicyContext) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    /// Decide whether the current user may create the proposed
    /// payload. Default behavior preserves compatibility by
    /// delegating to [`Policy::can_create`].
    fn can_create_payload<'a>(
        &'a self,
        ctx: &'a PolicyContext,
        _payload: &'a serde_json::Value,
    ) -> BoxFuture<'a, bool> {
        self.can_create(ctx)
    }

    /// Decide whether the current user may *update* the resource.
    fn can_update<'a>(&'a self, _ctx: &'a PolicyContext, _resource: &'a R) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    /// Decide whether the current user may make the proposed change to the
    /// resource. Use it for a rule on the new values, such as "nobody gives
    /// this record to another user". [`Policy::can_update`] sees the stored
    /// record only.
    ///
    /// This is a second check, not a replacement: it runs only after the
    /// `"update"` action is allowed. The default adds no rule.
    ///
    /// `payload` is the request's JSON as the client sent it, before the
    /// model's validation. It holds only the fields that the client wants to
    /// change, by their JSON names. If a field has a `#[serde(alias)]`, check
    /// that name too.
    fn can_update_payload<'a>(
        &'a self,
        _ctx: &'a PolicyContext,
        _resource: &'a R,
        _payload: &'a serde_json::Value,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    /// Decide whether the current user may *delete* the resource.
    fn can_delete<'a>(&'a self, _ctx: &'a PolicyContext, _resource: &'a R) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    /// Decide a custom verb. Defaults to dispatching the four
    /// built-ins by name. The `resource` argument is ignored when
    /// dispatching to `can_create`, since `can_create` operates
    /// pre-insert and has no resource instance.
    fn can<'a>(
        &'a self,
        action: &'a str,
        ctx: &'a PolicyContext,
        resource: &'a R,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match action {
                "show" | "read" => self.can_show(ctx, resource).await,
                "create" => self.can_create(ctx).await,
                "update" | "edit" => self.can_update(ctx, resource).await,
                "delete" | "destroy" => self.can_delete(ctx, resource).await,
                _ => false,
            }
        })
    }
}

// ── Scope trait ─────────────────────────────────────────────────

/// List-time companion to [`Policy`] for filtering record sets the
/// current user is allowed to read.
///
/// Default implementations return an **empty** list — fail closed.
/// `#[repository(scope = ...)]`-generated `GET /<api>` index
/// endpoints invoke the registered scope automatically; hand-
/// written list handlers can use the [`Scoped`] blanket trait to
/// invoke `Post::scope(&ctx).load(&mut db).await?`.
///
/// The scope's query has no tenant or soft-delete predicate unless it adds
/// one. The generated endpoint of a `tenant_scoped` or `soft_delete`
/// repository applies those rules to the rows the scope returns. [`Scoped`]
/// does not: it returns exactly what the scope returns.
///
/// The `db` feature gates the connection parameter — without it,
/// the trait still exists but `list` takes no connection (use
/// `ctx.pool` to acquire one if needed).
#[cfg(feature = "db")]
pub trait Scope<R: Send + Sync + 'static>: Send + Sync + 'static {
    /// Return the records the current user is allowed to read.
    ///
    /// The default impl returns `Ok(Vec::new())` so a missing
    /// scope opt-in fails closed. Implementations typically run a
    /// Diesel query through `conn`, applying whatever filters the
    /// active `ctx.user_id` / `ctx.roles` warrant.
    fn list<'a>(
        &'a self,
        _ctx: &'a PolicyContext,
        _conn: &'a mut crate::db::RuntimeConnection,
    ) -> BoxFuture<'a, crate::AutumnResult<Vec<R>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// `Scope` companion that compiles when the `db` feature is off.
/// The `db`-gated form takes `&mut RuntimeConnection` (the runtime
/// pool connection — `AsyncPgConnection` by default, the `SQLite`
/// wrapper under `--features sqlite`); this one has no connection arg.
#[cfg(not(feature = "db"))]
pub trait Scope<R: Send + Sync + 'static>: Send + Sync + 'static {
    fn list<'a>(&'a self, _ctx: &'a PolicyContext) -> BoxFuture<'a, crate::AutumnResult<Vec<R>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

// ── `Post::scope(&ctx).load(&mut db).await?` ergonomics ─────────

/// Deferred query handle returned by [`Scoped::scope`].
///
/// Holds a borrow on the [`PolicyContext`] so the registered
/// [`Scope`] for `R` can be resolved at `.load()` time. The
/// pattern mirrors Pundit's `policy_scope(Post)` and Phoenix's
/// `Bodyguard.scope/4`: a query you can run when the connection
/// is available.
pub struct ScopeQuery<'a, R: Send + Sync + 'static> {
    ctx: &'a PolicyContext,
    _marker: std::marker::PhantomData<fn() -> R>,
}

#[cfg(feature = "db")]
impl<R: Send + Sync + 'static> ScopeQuery<'_, R> {
    /// Load the records the current user is allowed to read.
    ///
    /// Resolves the [`Scope`] registered on the app's
    /// [`PolicyRegistry`] (carried in [`PolicyContext`]) and runs
    /// its `list` method against `conn`.
    ///
    /// # Errors
    ///
    /// Returns a `500` when no scope is registered for `R`; the
    /// scope's own errors otherwise.
    pub async fn load(
        self,
        conn: &mut crate::db::RuntimeConnection,
    ) -> crate::AutumnResult<Vec<R>> {
        let scope = self.ctx.policy_registry.scope::<R>().ok_or_else(|| {
            crate::AutumnError::from(std::io::Error::other(format!(
                "no scope registered for resource type {}",
                std::any::type_name::<R>()
            )))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR)
        })?;
        scope.list(self.ctx, conn).await
    }
}

#[cfg(not(feature = "db"))]
impl<R: Send + Sync + 'static> ScopeQuery<'_, R> {
    pub async fn load(self) -> crate::AutumnResult<Vec<R>> {
        let scope = self.ctx.policy_registry.scope::<R>().ok_or_else(|| {
            crate::AutumnError::from(std::io::Error::other(format!(
                "no scope registered for resource type {}",
                std::any::type_name::<R>()
            )))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR)
        })?;
        scope.list(self.ctx).await
    }
}

/// Blanket trait that adds `T::scope(&ctx)` to every type, so
/// hand-written list handlers can mirror the
/// `#[repository(scope = ...)]`-generated path:
///
/// ```rust,ignore
/// use autumn_web::authorization::Scoped;
///
/// let posts = Post::scope(&ctx).load(&mut db).await?;
/// ```
///
/// Auto-implemented for every `Send + Sync + 'static` type. Bring
/// the trait into scope with `use autumn_web::authorization::Scoped;`
/// (or via `autumn_web::prelude::*`) to use the syntax.
pub trait Scoped: Send + Sync + Sized + 'static {
    /// Open a deferred [`ScopeQuery`] for this type. Resolves the
    /// registered scope at `.load()` time, not here.
    #[must_use]
    fn scope(ctx: &PolicyContext) -> ScopeQuery<'_, Self> {
        ScopeQuery {
            ctx,
            _marker: std::marker::PhantomData,
        }
    }
}

impl<T: Send + Sync + 'static> Scoped for T {}

// ── PolicyRegistry ──────────────────────────────────────────────

/// Process-wide registry of resource → policy and resource →
/// scope bindings.
///
/// Stored on application state so handlers and
/// `#[repository]`-generated endpoints can resolve a policy by
/// resource type.
#[derive(Clone, Default)]
pub struct PolicyRegistry {
    inner: Arc<RwLock<RegistryInner>>,
}

#[derive(Default)]
struct RegistryInner {
    policies: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    scopes: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
}

impl PolicyRegistry {
    /// Register the [`Policy`] implementation for resource `R`.
    ///
    /// # Panics
    ///
    /// Panics if a policy is already registered for `R`. The issue
    /// spec is explicit: multiple policies per resource are not
    /// supported in this slice; double-registration must surface
    /// as a startup-time error rather than silent override.
    pub fn register_policy<R, P>(&self, policy: P)
    where
        R: Send + Sync + 'static,
        P: Policy<R>,
    {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = TypeId::of::<R>();
        assert!(
            !inner.policies.contains_key(&key),
            "Policy for {} already registered. Multiple policies per resource are not supported.",
            std::any::type_name::<R>()
        );
        let boxed: Arc<dyn Policy<R>> = Arc::new(policy);
        inner.policies.insert(key, Arc::new(boxed));
    }

    /// Register the [`Scope`] implementation for resource `R`.
    ///
    /// # Panics
    ///
    /// Panics if a scope is already registered for `R`.
    pub fn register_scope<R, S>(&self, scope: S)
    where
        R: Send + Sync + 'static,
        S: Scope<R>,
    {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = TypeId::of::<R>();
        assert!(
            !inner.scopes.contains_key(&key),
            "Scope for {} already registered. Multiple scopes per resource are not supported.",
            std::any::type_name::<R>()
        );
        let boxed: Arc<dyn Scope<R>> = Arc::new(scope);
        inner.scopes.insert(key, Arc::new(boxed));
    }

    /// Resolve the registered [`Policy`] for resource `R`.
    #[must_use]
    pub fn policy<R: Send + Sync + 'static>(&self) -> Option<Arc<dyn Policy<R>>> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .policies
            .get(&TypeId::of::<R>())
            .and_then(|a| a.downcast_ref::<Arc<dyn Policy<R>>>().cloned())
    }

    /// Resolve the registered [`Scope`] for resource `R`.
    #[must_use]
    pub fn scope<R: Send + Sync + 'static>(&self) -> Option<Arc<dyn Scope<R>>> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .scopes
            .get(&TypeId::of::<R>())
            .and_then(|a| a.downcast_ref::<Arc<dyn Scope<R>>>().cloned())
    }

    /// Returns `true` when a policy is registered for resource `R`.
    #[must_use]
    pub fn has_policy<R: Send + Sync + 'static>(&self) -> bool {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .policies
            .contains_key(&TypeId::of::<R>())
    }
}

impl std::fmt::Debug for PolicyRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("PolicyRegistry")
            .field("policies", &inner.policies.len())
            .field("scopes", &inner.scopes.len())
            .finish()
    }
}

// ── Forbidden response shape ────────────────────────────────────

/// HTTP status the framework returns when a [`Policy`] denies an
/// action.
///
/// Defaults to `404 Not Found` so unauthorized clients cannot
/// distinguish "the record exists but you cannot touch it" from
/// "the record does not exist." This mirrors Rails / Phoenix
/// defaults; flip to `403` via
/// `[security] forbidden_response = "403"` in `autumn.toml` when
/// the leak is acceptable (e.g. internal admin tooling).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ForbiddenResponse {
    /// Return `403 Forbidden`.
    Forbidden403,
    /// Return `404 Not Found` (default, hides existence).
    #[default]
    NotFound404,
}

impl ForbiddenResponse {
    /// HTTP status code for the deny response.
    #[must_use]
    pub const fn status(self) -> StatusCode {
        match self {
            Self::Forbidden403 => StatusCode::FORBIDDEN,
            Self::NotFound404 => StatusCode::NOT_FOUND,
        }
    }

    /// Human-readable message for the deny response body. Kept
    /// generic so a `404`-mode response does not accidentally
    /// reveal existence via the message text.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Forbidden403 => "forbidden",
            Self::NotFound404 => "not found",
        }
    }

    /// Build the [`AutumnError`](crate::AutumnError) used by the
    /// `#[authorize]` macro and `#[repository]`-generated
    /// endpoints when a policy denies an action.
    #[must_use]
    pub fn into_error(self) -> crate::AutumnError {
        crate::AutumnError::from(std::io::Error::other(self.message())).with_status(self.status())
    }
}

impl std::str::FromStr for ForbiddenResponse {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "403" | "forbidden" | "Forbidden" => Ok(Self::Forbidden403),
            "404" | "not_found" | "NotFound" | "" => Ok(Self::NotFound404),
            other => Err(format!(
                "invalid forbidden_response: {other:?} (expected \"403\" or \"404\")"
            )),
        }
    }
}

impl<'de> serde::Deserialize<'de> for ForbiddenResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

// ── Runtime authorization helpers ───────────────────────────────

/// Resolve the registered [`Policy`] for resource `R`, run the
/// named action, and return the configured deny response on
/// failure.
///
/// This is the workhorse called by the `#[authorize]` attribute
/// macro and by `#[repository(policy = ...)]`-generated handlers.
/// Hand-written handlers can call it directly to short-circuit a
/// route after loading the resource — the inline pattern that
/// replaces the hand-rolled `if record.author_id != user_id { ... }`
/// snippets the reddit-clone migration removes.
///
/// # Errors
///
/// Returns the configured [`ForbiddenResponse`] error when the
/// policy denies the action, or a `500` when no policy is
/// registered for `R`.
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
/// use autumn_web::authorization::authorize;
///
/// async fn delete_post(
///     state: AppState,
///     session: Session,
///     mut db: Db,
///     post: Post,
/// ) -> AutumnResult<()> {
///     authorize::<Post>(&state, &session, "delete", &post).await?;
///     // ... actually delete
///     Ok(())
/// }
/// ```
pub async fn authorize<R>(
    state: &impl ProvideAuthorizationState,
    session: &Session,
    action: &str,
    resource: &R,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let policy = state.policy_registry().policy::<R>().ok_or_else(|| {
        crate::AutumnError::from(std::io::Error::other(format!(
            "no policy registered for resource type {}",
            std::any::type_name::<R>()
        )))
        .with_status(StatusCode::INTERNAL_SERVER_ERROR)
    })?;

    let ctx = PolicyContext::from_request(state, session).await;

    if policy.can(action, &ctx, resource).await {
        Ok(())
    } else {
        Err(state.forbidden_response().into_error())
    }
}

/// Like [`authorize`], but additionally threads the authenticating token's
/// granted scopes into the [`PolicyContext`] so the policy can decide on
/// `ctx.has_scope(...)`.
///
/// Use from hand-written handlers that authorize a service principal: extract
/// `Option<Extension<ApiTokenScopes>>` and pass it through. A pure service
/// token (no session user) is authorized purely on its scopes.
///
/// # Errors
///
/// Returns the configured deny response when the policy denies. Returns `500`
/// when no policy is registered for `R`.
pub async fn authorize_with_scopes<R>(
    state: &crate::AppState,
    session: &Session,
    scopes: Option<&crate::auth::ApiTokenScopes>,
    action: &str,
    resource: &R,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let policy = state.policy_registry().policy::<R>().ok_or_else(|| {
        crate::AutumnError::from(std::io::Error::other(format!(
            "no policy registered for resource type {}",
            std::any::type_name::<R>()
        )))
        .with_status(StatusCode::INTERNAL_SERVER_ERROR)
    })?;

    let ctx = PolicyContext::from_request_parts(state, session, scopes).await;

    if policy.can(action, &ctx, resource).await {
        Ok(())
    } else {
        Err(state.forbidden_response().into_error())
    }
}

/// Internal alias used by the `#[authorize]` proc-macro and the
/// `#[repository(policy = ...)]` generated handlers. **Not part of
/// the public API** — call [`authorize`] from user code.
#[doc(hidden)]
pub async fn __check_policy<R>(
    state: &impl ProvideAuthorizationState,
    session: &Session,
    action: &str,
    resource: &R,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    authorize(state, session, action, resource).await
}

/// Scope-aware variant of [`__check_policy`] emitted by the `#[authorize]`
/// proc-macro. Threads the authenticating token's granted scopes into the
/// [`PolicyContext`] so policies can decide on `ctx.has_scope(...)`.
///
/// **Not part of the public API** — call [`authorize_with_scopes`] from user
/// code.
#[doc(hidden)]
pub async fn __check_policy_scoped<R>(
    state: &crate::AppState,
    session: &Session,
    scopes: Option<&crate::auth::ApiTokenScopes>,
    action: &str,
    resource: &R,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    authorize_with_scopes(state, session, scopes, action, resource).await
}

/// Pre-insert authorization helper for the
/// `#[repository(policy = ...)]`-generated `POST` endpoint.
///
/// Resolves the registered [`Policy`] for `R` and calls
/// [`Policy::can_create`] *before* the row is persisted, closing
/// the "deny still wrote a row" hole that catches naive
/// after-the-fact policy checks. Use [`authorize_create`] from user
/// code; this is the framework's backward-compatible `__`-prefixed
/// alias for older macro output.
#[doc(hidden)]
pub async fn __check_policy_create<R>(
    state: &impl ProvideAuthorizationState,
    session: &Session,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    authorize_create::<R>(state, session).await
}

/// Payload-aware pre-insert authorization helper for
/// `#[repository(policy = ...)]`-generated `POST` endpoints.
///
/// Newer macro output uses this helper when it has the raw JSON
/// request payload available. The two-argument
/// [`__check_policy_create`] alias is kept so applications compiled
/// with older `autumn-macros` output remain source-compatible when
/// only `autumn-web` is upgraded.
#[doc(hidden)]
pub async fn __check_policy_create_payload<R>(
    state: &impl ProvideAuthorizationState,
    session: &Session,
    payload: &serde_json::Value,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    authorize_create_payload::<R>(state, session, payload).await
}

/// Scope-aware variant of [`__check_policy_create_payload`] emitted by the
/// `#[repository(policy = ...)]` proc-macro. Threads the authenticating token's
/// granted scopes into the [`PolicyContext`] so policies can decide on
/// `ctx.has_scope(...)`.
///
/// **Not part of the public API.**
#[doc(hidden)]
pub async fn __check_policy_create_payload_scoped<R>(
    state: &crate::AppState,
    session: &Session,
    scopes: Option<&crate::auth::ApiTokenScopes>,
    payload: &serde_json::Value,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let policy = state.policy_registry().policy::<R>().ok_or_else(|| {
        crate::AutumnError::from(std::io::Error::other(format!(
            "no policy registered for resource type {}",
            std::any::type_name::<R>()
        )))
        .with_status(StatusCode::INTERNAL_SERVER_ERROR)
    })?;
    let ctx = PolicyContext::from_request_parts(state, session, scopes).await;
    if policy.can_create_payload(&ctx, payload).await {
        Ok(())
    } else {
        Err(state.forbidden_response().into_error())
    }
}

/// Decode the body of a generated, policy-backed write.
///
/// A policy looks a field up by its name in the JSON body. serde also decodes
/// a struct from an array, where the fields have no names, so the policy
/// would find nothing to refuse. Such a body is a `422`.
///
/// **Not part of the public API.**
#[doc(hidden)]
pub fn __decode_policy_payload<T: serde::de::DeserializeOwned>(
    payload: &serde_json::Value,
) -> crate::AutumnResult<T> {
    if !payload.is_object() {
        return Err(crate::AutumnError::unprocessable_msg(
            "the request body must be a JSON object",
        ));
    }
    serde_json::from_value(payload.clone())
        .map_err(|err| crate::AutumnError::unprocessable_msg(err.to_string()))
}

/// Pre-update authorization helper for the
/// `#[repository(policy = ...)]`-generated `PUT` endpoint.
///
/// **Not part of the public API** — call [`authorize_update_payload`] from
/// user code.
#[doc(hidden)]
pub async fn __check_policy_update_payload_scoped<R>(
    state: &crate::AppState,
    session: &Session,
    scopes: Option<&crate::auth::ApiTokenScopes>,
    resource: &R,
    payload: &serde_json::Value,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let ctx = PolicyContext::from_request_parts(state, session, scopes).await;
    check_update_payload(state, &ctx, resource, payload).await
}

/// `"update"` on the stored record first, then the rule on the new values.
/// The first check goes through [`Policy::can`], so a policy that overrides
/// `can` keeps its own `"update"` rule.
async fn check_update_payload<R>(
    state: &impl ProvideAuthorizationState,
    ctx: &PolicyContext,
    resource: &R,
    payload: &serde_json::Value,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let policy = state.policy_registry().policy::<R>().ok_or_else(|| {
        crate::AutumnError::from(std::io::Error::other(format!(
            "no policy registered for resource type {}",
            std::any::type_name::<R>()
        )))
        .with_status(StatusCode::INTERNAL_SERVER_ERROR)
    })?;

    if policy.can("update", ctx, resource).await
        && policy.can_update_payload(ctx, resource, payload).await
    {
        Ok(())
    } else {
        Err(state.forbidden_response().into_error())
    }
}

/// Run a policy's `can_create` check before persisting a new record.
///
/// Mirrors [`authorize`] but takes no resource argument: at create
/// time, no record instance exists yet, so policies decide based on
/// `ctx.user_id` and `ctx.roles` alone.
///
/// # Errors
///
/// Returns the configured deny response when the policy denies.
/// Returns `500` when no policy is registered for `R`.
pub async fn authorize_create<R>(
    state: &impl ProvideAuthorizationState,
    session: &Session,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let policy = state.policy_registry().policy::<R>().ok_or_else(|| {
        crate::AutumnError::from(std::io::Error::other(format!(
            "no policy registered for resource type {}",
            std::any::type_name::<R>()
        )))
        .with_status(StatusCode::INTERNAL_SERVER_ERROR)
    })?;

    let ctx = PolicyContext::from_request(state, session).await;

    if policy.can_create(&ctx).await {
        Ok(())
    } else {
        Err(state.forbidden_response().into_error())
    }
}

/// Run a policy's payload-aware `can_create_payload` check before
/// persisting a new record.
///
/// Use this when a create policy must inspect the proposed JSON
/// payload before insert, such as tenant/owner invariants. Existing
/// custom handlers that only need context-based create authorization
/// should keep calling [`authorize_create`].
///
/// # Errors
///
/// Returns the configured deny response when the policy denies.
/// Returns `500` when no policy is registered for `R`.
pub async fn authorize_create_payload<R>(
    state: &impl ProvideAuthorizationState,
    session: &Session,
    payload: &serde_json::Value,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let policy = state.policy_registry().policy::<R>().ok_or_else(|| {
        crate::AutumnError::from(std::io::Error::other(format!(
            "no policy registered for resource type {}",
            std::any::type_name::<R>()
        )))
        .with_status(StatusCode::INTERNAL_SERVER_ERROR)
    })?;

    let ctx = PolicyContext::from_request(state, session).await;

    if policy.can_create_payload(&ctx, payload).await {
        Ok(())
    } else {
        Err(state.forbidden_response().into_error())
    }
}

/// Run a policy's `"update"` check and its [`Policy::can_update_payload`]
/// check before a change to `resource` is written.
///
/// Use this in a hand-written update handler when the policy has a rule on
/// the new values. `payload` is the proposed change as JSON. [`authorize`]
/// with `"update"` checks the stored record only.
///
/// # Errors
///
/// Returns the configured deny response when the policy denies.
/// Returns `500` when no policy is registered for `R`.
pub async fn authorize_update_payload<R>(
    state: &impl ProvideAuthorizationState,
    session: &Session,
    resource: &R,
    payload: &serde_json::Value,
) -> crate::AutumnResult<()>
where
    R: Send + Sync + 'static,
{
    let ctx = PolicyContext::from_request(state, session).await;
    check_update_payload(state, &ctx, resource, payload).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Debug, Clone, PartialEq)]
    struct Note {
        author_id: i64,
    }

    #[derive(Default)]
    struct AdminOrOwnerPolicy;

    impl Policy<Note> for AdminOrOwnerPolicy {
        fn can_show<'a>(&'a self, _ctx: &'a PolicyContext, _note: &'a Note) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }
        fn can_update<'a>(&'a self, ctx: &'a PolicyContext, note: &'a Note) -> BoxFuture<'a, bool> {
            Box::pin(
                async move { ctx.has_role("admin") || ctx.user_id_i64() == Some(note.author_id) },
            )
        }
        fn can_delete<'a>(
            &'a self,
            ctx: &'a PolicyContext,
            _note: &'a Note,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async move { ctx.has_role("admin") })
        }
    }

    fn ctx(user_id: Option<&str>, role: Option<&str>) -> PolicyContext {
        let session = Session::new_for_test(String::new(), HashMap::new());
        PolicyContext {
            session,
            user_id: user_id.map(crate::auth::UserId::from),
            roles: role.into_iter().map(str::to_owned).collect(),
            scopes: Vec::new(),
            #[cfg(feature = "db")]
            pool: None,
            policy_registry: PolicyRegistry::default(),
        }
    }

    // ── mTLS machine identity (#1640) ───────────────────────────────

    #[cfg(feature = "tls")]
    #[tokio::test]
    async fn client_identity_is_absent_outside_an_mtls_request() {
        let c = ctx(Some("1"), None);
        assert!(c.client_identity().is_none());
        assert!(!c.has_client_identity());
        assert!(!c.client_has_san("URI:spiffe://acme/svc/orders"));
    }

    #[cfg(feature = "tls")]
    #[tokio::test]
    async fn a_policy_can_decide_on_the_verified_machine_identity() {
        use std::sync::Arc;

        use crate::tls::client_auth::{ClientIdentity, with_client_identity};

        let identity = Arc::new(ClientIdentity::new_for_test(
            "svc-orders",
            vec!["URI:spiffe://acme/svc/orders".to_owned()],
        ));

        with_client_identity(Some(identity), async {
            let c = ctx(None, None);
            assert!(c.has_client_identity());
            assert!(c.client_has_san("URI:spiffe://acme/svc/orders"));
            assert!(!c.client_has_san("URI:spiffe://acme/svc/billing"));
            assert_eq!(
                c.client_identity()
                    .expect("identity in scope")
                    .common_name(),
                Some("svc-orders")
            );
        })
        .await;

        // The scope ends with the request: nothing leaks to the next one.
        assert!(!ctx(None, None).has_client_identity());
    }

    #[tokio::test]
    async fn default_impls_deny() {
        struct EmptyPolicy;
        impl Policy<Note> for EmptyPolicy {}
        let policy = EmptyPolicy;
        let c = ctx(Some("1"), None);
        let n = Note { author_id: 1 };
        assert!(!policy.can_show(&c, &n).await);
        assert!(!policy.can_create(&c).await);
        assert!(!policy.can_update(&c, &n).await);
        assert!(!policy.can_delete(&c, &n).await);
        assert!(!policy.can("publish", &c, &n).await);
    }

    #[tokio::test]
    async fn owner_can_update() {
        let policy = AdminOrOwnerPolicy;
        let c = ctx(Some("42"), None);
        let n = Note { author_id: 42 };
        assert!(policy.can_update(&c, &n).await);
        assert!(!policy.can_delete(&c, &n).await);
    }

    #[tokio::test]
    async fn non_owner_cannot_update() {
        let policy = AdminOrOwnerPolicy;
        let c = ctx(Some("99"), None);
        let n = Note { author_id: 42 };
        assert!(!policy.can_update(&c, &n).await);
    }

    #[tokio::test]
    async fn admin_can_delete() {
        let policy = AdminOrOwnerPolicy;
        let c = ctx(Some("99"), Some("admin"));
        let n = Note { author_id: 42 };
        assert!(policy.can_delete(&c, &n).await);
    }

    #[tokio::test]
    async fn can_dispatches_named_actions() {
        let policy = AdminOrOwnerPolicy;
        let c = ctx(Some("42"), None);
        let n = Note { author_id: 42 };
        assert!(policy.can("show", &c, &n).await);
        assert!(policy.can("update", &c, &n).await);
        assert!(policy.can("edit", &c, &n).await);
        assert!(!policy.can("publish", &c, &n).await);
    }

    #[test]
    fn policy_registry_stores_and_resolves() {
        let registry = PolicyRegistry::default();
        registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
        assert!(registry.has_policy::<Note>());
        assert!(registry.policy::<Note>().is_some());
        assert!(registry.scope::<Note>().is_none());
    }

    #[test]
    #[should_panic(expected = "already registered")]
    fn double_policy_registration_panics() {
        let registry = PolicyRegistry::default();
        registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
        registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
    }

    /// A rejected double registration panics while it holds the write lock.
    /// The registry must still answer lookups after that.
    #[test]
    fn registry_still_resolves_after_a_registration_panic() {
        let registry = PolicyRegistry::default();
        registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
        let second = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
        }));
        assert!(second.is_err());
        assert!(registry.inner.is_poisoned());

        assert!(registry.has_policy::<Note>());
        assert!(registry.policy::<Note>().is_some());
        assert!(registry.scope::<Note>().is_none());
    }

    #[test]
    fn forbidden_response_default_is_404() {
        let resp = ForbiddenResponse::default();
        assert_eq!(resp, ForbiddenResponse::NotFound404);
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn forbidden_response_parses_strings() {
        assert_eq!(
            "403".parse::<ForbiddenResponse>().unwrap(),
            ForbiddenResponse::Forbidden403
        );
        assert_eq!(
            "404".parse::<ForbiddenResponse>().unwrap(),
            ForbiddenResponse::NotFound404
        );
        assert_eq!(
            "forbidden".parse::<ForbiddenResponse>().unwrap(),
            ForbiddenResponse::Forbidden403
        );
        assert!("418".parse::<ForbiddenResponse>().is_err());
    }

    #[test]
    fn policy_context_helpers() {
        let c = ctx(Some("42"), Some("editor"));
        assert!(c.is_authenticated());
        assert_eq!(c.user_id_i64(), Some(42));
        assert!(c.has_role("editor"));
        assert!(!c.has_role("admin"));
        assert!(c.has_any_role(["admin", "editor"]));
        assert!(!c.has_any_role(["viewer", "guest"]));
    }

    #[test]
    fn anonymous_context_is_not_authenticated() {
        let c = ctx(None, None);
        assert!(!c.is_authenticated());
        assert!(c.user_id_i64().is_none());
        assert!(!c.has_role("admin"));
        assert!(!c.has_any_role(["admin", "editor"]));
    }

    #[test]
    fn user_id_i64_handles_non_numeric_session_value() {
        let c = ctx(Some("not-a-number"), None);
        assert!(c.user_id_i64().is_none());
    }

    #[test]
    fn scope_accessors_mirror_roles() {
        let c = ctx(Some("42"), Some("editor"))
            .with_scopes(vec!["posts:read".to_owned(), "posts:write".to_owned()]);
        assert!(c.has_scope("posts:read"));
        assert!(!c.has_scope("posts:delete"));
        assert!(c.has_any_scope(["posts:delete", "posts:write"]));
        assert!(!c.has_any_scope(["a", "b"]));
        assert!(c.has_all_scopes(["posts:read", "posts:write"]));
        assert!(!c.has_all_scopes(["posts:read", "posts:delete"]));
        // Empty requirement is vacuously satisfied.
        assert!(c.has_all_scopes(std::iter::empty::<&str>()));
    }

    #[test]
    fn non_user_principal_authorizes_purely_on_scopes() {
        let c = ctx(None, None).with_scopes(vec!["posts:write".to_owned()]);
        assert!(!c.is_authenticated());
        assert!(c.user_id_i64().is_none());
        assert!(!c.has_role("admin"));
        assert!(c.has_scope("posts:write"));
    }

    #[tokio::test]
    async fn from_session_leaves_scopes_empty() {
        let session = session_with(Some("42"), Some("editor"));
        let c = PolicyContext::from_session(&session, "user_id").await;
        assert!(c.scopes.is_empty());
        assert!(!c.has_scope("posts:read"));
    }

    #[tokio::test]
    async fn from_session_seeds_current_actor_for_authenticated_user() {
        // Mirrors the request path: middleware opens an empty actor scope, then a policy check
        // resolves the session user, who must become the ambient actor (#1383).
        crate::current::scope_request(async {
            assert_eq!(crate::current::Current::actor(), None);
            let session = session_with(Some("42"), Some("editor"));
            let c = PolicyContext::from_session(&session, "user_id").await;
            assert_eq!(
                c.user_id.as_ref().map(crate::auth::UserId::as_str),
                Some("42")
            );
            assert_eq!(crate::current::Current::actor(), Some("42".into()));
        })
        .await;
    }

    #[tokio::test]
    async fn from_session_leaves_current_actor_none_for_anonymous() {
        crate::current::scope_request(async {
            let session = session_with(None, None);
            let c = PolicyContext::from_session(&session, "user_id").await;
            assert!(c.user_id.is_none());
            assert_eq!(crate::current::Current::actor(), None);
        })
        .await;
    }

    #[tokio::test]
    async fn from_session_does_not_override_existing_actor() {
        // A principal already in scope (bearer token, `RequireAuth`, `with_actor`) must win over
        // a session cookie for a different user.
        crate::current::scope_request(async {
            crate::current::Current::set_actor("token-principal".to_owned());
            let session = session_with(Some("42"), Some("editor"));
            let c = PolicyContext::from_session(&session, "user_id").await;
            assert_eq!(
                c.user_id.as_ref().map(crate::auth::UserId::as_str),
                Some("42")
            );
            assert_eq!(
                crate::current::Current::actor(),
                Some("token-principal".into())
            );
        })
        .await;
    }

    #[test]
    fn forbidden_response_status_and_message_round_trip() {
        assert_eq!(
            ForbiddenResponse::Forbidden403.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ForbiddenResponse::NotFound404.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(ForbiddenResponse::Forbidden403.message(), "forbidden");
        assert_eq!(ForbiddenResponse::NotFound404.message(), "not found");
    }

    #[test]
    fn forbidden_response_into_error_carries_status_and_message() {
        let err = ForbiddenResponse::NotFound404.into_error();
        assert_eq!(err.status(), StatusCode::NOT_FOUND);
        assert_eq!(err.to_string(), "not found");

        let err = ForbiddenResponse::Forbidden403.into_error();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert_eq!(err.to_string(), "forbidden");
    }

    #[test]
    fn forbidden_response_parses_empty_string_as_default_404() {
        assert_eq!(
            "".parse::<ForbiddenResponse>().unwrap(),
            ForbiddenResponse::NotFound404
        );
        assert_eq!(
            "not_found".parse::<ForbiddenResponse>().unwrap(),
            ForbiddenResponse::NotFound404
        );
        assert_eq!(
            "NotFound".parse::<ForbiddenResponse>().unwrap(),
            ForbiddenResponse::NotFound404
        );
        assert_eq!(
            "Forbidden".parse::<ForbiddenResponse>().unwrap(),
            ForbiddenResponse::Forbidden403
        );
    }

    #[test]
    fn forbidden_response_parse_error_carries_input_value() {
        let err = "418".parse::<ForbiddenResponse>().unwrap_err();
        assert!(err.contains("418"));
        assert!(err.contains("403"));
        assert!(err.contains("404"));
    }

    #[test]
    fn forbidden_response_deserializes_from_toml() {
        #[derive(Debug, serde::Deserialize)]
        struct Holder {
            value: ForbiddenResponse,
        }
        let h: Holder = toml::from_str(r#"value = "403""#).unwrap();
        assert_eq!(h.value, ForbiddenResponse::Forbidden403);
        let h: Holder = toml::from_str(r#"value = "404""#).unwrap();
        assert_eq!(h.value, ForbiddenResponse::NotFound404);
        let err = toml::from_str::<Holder>(r#"value = "418""#).unwrap_err();
        assert!(err.to_string().contains("418"));
    }

    #[test]
    fn registry_scope_double_registration_panics_with_clear_message() {
        let registry = PolicyRegistry::default();
        registry.register_scope::<Note, _>(EmptyScope);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            registry.register_scope::<Note, _>(EmptyScope);
        }))
        .unwrap_err();
        let msg = panicked
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panicked.downcast_ref::<&'static str>().copied())
            .unwrap_or("");
        assert!(
            msg.contains("already registered"),
            "expected double-registration panic, got {msg:?}"
        );
    }

    struct OtherResource;
    struct OtherPolicy;
    impl Policy<OtherResource> for OtherPolicy {}
    struct ThirdResource;
    struct EmptyScope;
    impl Scope<Note> for EmptyScope {}

    #[test]
    fn registry_resolves_distinct_resource_types_independently() {
        let registry = PolicyRegistry::default();
        registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
        registry.register_policy::<OtherResource, _>(OtherPolicy);

        assert!(registry.has_policy::<Note>());
        assert!(registry.has_policy::<OtherResource>());
        // Resources without registrations don't false-positive.
        assert!(!registry.has_policy::<ThirdResource>());
        assert!(registry.scope::<Note>().is_none());
    }

    #[test]
    fn registry_debug_shows_counts() {
        let registry = PolicyRegistry::default();
        registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
        registry.register_scope::<Note, _>(EmptyScope);
        let dbg = format!("{registry:?}");
        assert!(dbg.contains("PolicyRegistry"));
        assert!(dbg.contains("policies"));
        assert!(dbg.contains("scopes"));
    }

    #[derive(Clone)]
    struct MockState {
        policy_registry: PolicyRegistry,
        forbidden_response: ForbiddenResponse,
        auth_session_key: String,
    }

    impl ProvideAuthorizationState for MockState {
        fn policy_registry(&self) -> &PolicyRegistry {
            &self.policy_registry
        }

        fn auth_session_key(&self) -> &str {
            &self.auth_session_key
        }

        fn forbidden_response(&self) -> &ForbiddenResponse {
            &self.forbidden_response
        }

        #[cfg(feature = "db")]
        fn pool(
            &self,
        ) -> Option<&diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>
        {
            None
        }
    }

    impl MockState {
        fn with_forbidden_response(mut self, forbidden: ForbiddenResponse) -> Self {
            self.forbidden_response = forbidden;
            self
        }
    }

    fn detached_state() -> MockState {
        MockState {
            policy_registry: PolicyRegistry::default(),
            forbidden_response: ForbiddenResponse::default(),
            auth_session_key: "user_id".to_owned(),
        }
    }

    fn detached_state_with(registry: PolicyRegistry, forbidden: ForbiddenResponse) -> MockState {
        let mut state = detached_state().with_forbidden_response(forbidden);
        state.policy_registry = registry;
        state
    }

    fn session_with(user_id: Option<&str>, role: Option<&str>) -> Session {
        let mut data = HashMap::new();
        if let Some(u) = user_id {
            data.insert("user_id".to_owned(), u.to_owned());
        }
        if let Some(r) = role {
            data.insert("role".to_owned(), r.to_owned());
        }
        Session::new_for_test(String::new(), data)
    }

    #[tokio::test]
    async fn authorize_returns_500_when_no_policy_registered() {
        let state = detached_state_with(PolicyRegistry::default(), ForbiddenResponse::default());
        let session = session_with(Some("42"), None);
        let n = Note { author_id: 42 };
        let err = authorize::<Note>(&state, &session, "update", &n)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn authorize_returns_configured_deny_when_policy_denies() {
        let registry = PolicyRegistry::default();
        registry.register_policy::<Note, _>(AdminOrOwnerPolicy);
        let state = detached_state_with(registry.clone(), ForbiddenResponse::Forbidden403);

        let session = session_with(Some("99"), None); // not the owner, no role
        let n = Note { author_id: 42 };
        let err = authorize::<Note>(&state, &session, "update", &n)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn authorize_returns_ok_when_policy_allows() {
        let state = detached_state();
        state
            .policy_registry()
            .register_policy::<Note, _>(AdminOrOwnerPolicy);
        let session = session_with(Some("42"), None); // owner
        let n = Note { author_id: 42 };
        authorize::<Note>(&state, &session, "update", &n)
            .await
            .expect("owner is allowed to update");
    }

    #[tokio::test]
    async fn authorize_create_returns_500_when_no_policy_registered() {
        let state = detached_state();
        let session = session_with(Some("42"), None);
        let err = authorize_create::<Note>(&state, &session)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn authorize_create_dispatches_can_create() {
        struct AuthOnlyCreatePolicy;
        impl Policy<Note> for AuthOnlyCreatePolicy {
            fn can_create<'a>(&'a self, ctx: &'a PolicyContext) -> BoxFuture<'a, bool> {
                Box::pin(async move { ctx.is_authenticated() })
            }
        }

        let state = detached_state().with_forbidden_response(ForbiddenResponse::Forbidden403);
        state
            .policy_registry()
            .register_policy::<Note, _>(AuthOnlyCreatePolicy);

        let anon = session_with(None, None);
        let err = authorize_create::<Note>(&state, &anon).await.unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        let user = session_with(Some("1"), None);
        authorize_create::<Note>(&state, &user)
            .await
            .expect("authenticated user passes can_create");
    }

    #[tokio::test]
    async fn authorize_create_payload_dispatches_can_create_payload() {
        struct OwnerPayloadPolicy;
        impl Policy<Note> for OwnerPayloadPolicy {
            fn can_create_payload<'a>(
                &'a self,
                ctx: &'a PolicyContext,
                payload: &'a serde_json::Value,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move {
                    payload.get("author_id").and_then(serde_json::Value::as_i64)
                        == ctx.user_id_i64()
                })
            }
        }

        let state = detached_state().with_forbidden_response(ForbiddenResponse::Forbidden403);
        state
            .policy_registry()
            .register_policy::<Note, _>(OwnerPayloadPolicy);

        let user = session_with(Some("1"), None);
        let own_payload = serde_json::json!({"author_id": 1});
        authorize_create_payload::<Note>(&state, &user, &own_payload)
            .await
            .expect("owner payload passes can_create_payload");

        let other_payload = serde_json::json!({"author_id": 2});
        let err = authorize_create_payload::<Note>(&state, &user, &other_payload)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn authorize_update_payload_needs_both_checks() {
        /// Its `"update"` rule is in `can`, not in `can_update`.
        struct KeepOwnerPolicy;
        impl Policy<Note> for KeepOwnerPolicy {
            fn can<'a>(
                &'a self,
                action: &'a str,
                ctx: &'a PolicyContext,
                note: &'a Note,
            ) -> BoxFuture<'a, bool> {
                Box::pin(
                    async move { action == "update" && ctx.user_id_i64() == Some(note.author_id) },
                )
            }
            fn can_update_payload<'a>(
                &'a self,
                _ctx: &'a PolicyContext,
                note: &'a Note,
                payload: &'a serde_json::Value,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move {
                    payload
                        .get("author_id")
                        .is_none_or(|owner| owner.as_i64() == Some(note.author_id))
                })
            }
        }

        let state =
            crate::AppState::detached().with_forbidden_response(ForbiddenResponse::Forbidden403);
        let note = Note { author_id: 1 };
        let owner = session_with(Some("1"), None);
        let edit = serde_json::json!({"title": "new"});

        let err = authorize_update_payload(&state, &owner, &note, &edit)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);

        state
            .policy_registry()
            .register_policy::<Note, _>(KeepOwnerPolicy);
        authorize_update_payload(&state, &owner, &note, &edit)
            .await
            .expect("the owner edits their note");
        // The generated `PUT` endpoint goes through this one.
        __check_policy_update_payload_scoped(&state, &owner, None, &note, &edit)
            .await
            .expect("the owner edits their note");

        let give_away = serde_json::json!({"author_id": 2});
        let err = authorize_update_payload(&state, &owner, &note, &give_away)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        let err = __check_policy_update_payload_scoped(&state, &owner, None, &note, &give_away)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        let stranger = session_with(Some("2"), None);
        let err = authorize_update_payload(&state, &stranger, &note, &edit)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn a_policy_payload_is_a_json_object() {
        #[derive(Debug, serde::Deserialize)]
        struct Change {
            author_id: i64,
        }

        let change: Change =
            __decode_policy_payload(&serde_json::json!({"author_id": 7})).expect("an object");
        assert_eq!(change.author_id, 7);

        // serde reads the struct from an array too, but it has no field names.
        for body in [
            serde_json::json!([7]),
            serde_json::json!({"author_id": "x"}),
        ] {
            let err = __decode_policy_payload::<Change>(&body).unwrap_err();
            assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        }
    }

    #[tokio::test]
    async fn check_policy_create_alias_preserves_two_arg_shape() {
        struct AuthOnlyCreatePolicy;
        impl Policy<Note> for AuthOnlyCreatePolicy {
            fn can_create<'a>(&'a self, ctx: &'a PolicyContext) -> BoxFuture<'a, bool> {
                Box::pin(async move { ctx.is_authenticated() })
            }
        }

        let state = detached_state().with_forbidden_response(ForbiddenResponse::Forbidden403);
        state
            .policy_registry()
            .register_policy::<Note, _>(AuthOnlyCreatePolicy);

        let anon = session_with(None, None);
        let err = __check_policy_create::<Note>(&state, &anon)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        let user = session_with(Some("1"), None);
        __check_policy_create::<Note>(&state, &user)
            .await
            .expect("old generated create policy alias remains compatible");
    }

    #[tokio::test]
    async fn check_policy_create_payload_alias_dispatches_payload() {
        struct OwnerPayloadPolicy;
        impl Policy<Note> for OwnerPayloadPolicy {
            fn can_create_payload<'a>(
                &'a self,
                ctx: &'a PolicyContext,
                payload: &'a serde_json::Value,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move {
                    payload.get("author_id").and_then(serde_json::Value::as_i64)
                        == ctx.user_id_i64()
                })
            }
        }

        let state = detached_state().with_forbidden_response(ForbiddenResponse::Forbidden403);
        state
            .policy_registry()
            .register_policy::<Note, _>(OwnerPayloadPolicy);

        let user = session_with(Some("1"), None);
        let payload = serde_json::json!({"author_id": 1});
        __check_policy_create_payload::<Note>(&state, &user, &payload)
            .await
            .expect("new generated create policy alias passes payload");
    }

    #[tokio::test]
    async fn check_policy_alias_round_trips() {
        let state = detached_state();
        state
            .policy_registry()
            .register_policy::<Note, _>(AdminOrOwnerPolicy);
        let session = session_with(Some("42"), None);
        let n = Note { author_id: 42 };
        __check_policy::<Note>(&state, &session, "update", &n)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn from_request_clones_pool_and_registry_from_state() {
        let state = detached_state();
        state
            .policy_registry()
            .register_policy::<Note, _>(AdminOrOwnerPolicy);
        let session = session_with(Some("7"), Some("admin"));
        let ctx = PolicyContext::from_request(&state, &session).await;
        assert_eq!(
            ctx.user_id.as_ref().map(crate::auth::UserId::as_str),
            Some("7")
        );
        assert!(ctx.has_role("admin"));
        assert!(ctx.policy_registry.has_policy::<Note>());
    }

    #[tokio::test]
    async fn scoped_blanket_trait_constructible_without_registered_scope() {
        let state = detached_state();
        let session = session_with(Some("1"), None);
        let ctx = PolicyContext::from_request(&state, &session).await;
        let _query = Note::scope(&ctx);
        // A missing scope surfaces at `.load()`, not at `scope(&ctx)`; `load` itself is covered
        // by the testcontainer suite.
        assert!(ctx.policy_registry.scope::<Note>().is_none());
    }

    // ── authorize_with_scopes ──────────────────────────────────────────────────

    #[tokio::test]
    async fn authorize_with_scopes_returns_500_when_no_policy_registered() {
        let state = crate::AppState::detached();
        let session = session_with(None, None);
        let err =
            authorize_with_scopes::<Note>(&state, &session, None, "update", &Note { author_id: 1 })
                .await
                .unwrap_err();
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn authorize_with_scopes_returns_deny_when_policy_denies() {
        let state =
            crate::AppState::detached().with_forbidden_response(ForbiddenResponse::Forbidden403);
        state
            .policy_registry()
            .register_policy::<Note, _>(AdminOrOwnerPolicy);
        let session = session_with(Some("99"), None); // not owner, no admin role
        let n = Note { author_id: 42 };
        let err = authorize_with_scopes::<Note>(&state, &session, None, "update", &n)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn authorize_with_scopes_threads_scopes_into_policy_context() {
        struct ScopeGatedPolicy;
        impl Policy<Note> for ScopeGatedPolicy {
            fn can_update<'a>(
                &'a self,
                ctx: &'a PolicyContext,
                _doc: &'a Note,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move { ctx.has_scope("posts:write") })
            }
        }

        let state = crate::AppState::detached();
        state
            .policy_registry()
            .register_policy::<Note, _>(ScopeGatedPolicy);
        let session = session_with(None, None);
        let n = Note { author_id: 1 };
        let scopes = crate::auth::ApiTokenScopes(vec!["posts:write".to_owned()]);

        // Scopes present → allow.
        authorize_with_scopes::<Note>(&state, &session, Some(&scopes), "update", &n)
            .await
            .expect("scope allows update");

        // No scopes → deny (default 404).
        authorize_with_scopes::<Note>(&state, &session, None, "update", &n)
            .await
            .unwrap_err();
    }

    #[tokio::test]
    async fn from_request_parts_propagates_scopes() {
        let state = crate::AppState::detached();
        let session = session_with(Some("7"), Some("admin"));
        let scopes = crate::auth::ApiTokenScopes(vec!["posts:write".to_owned()]);
        let ctx = PolicyContext::from_request_parts(&state, &session, Some(&scopes)).await;
        assert_eq!(
            ctx.user_id.as_ref().map(crate::auth::UserId::as_str),
            Some("7")
        );
        assert!(ctx.has_role("admin"));
        assert!(ctx.has_scope("posts:write"));
        assert!(!ctx.has_scope("posts:read"));
    }

    #[tokio::test]
    async fn from_request_parts_with_no_scopes_leaves_scopes_empty() {
        let state = crate::AppState::detached();
        let session = session_with(Some("7"), None);
        let ctx = PolicyContext::from_request_parts(&state, &session, None).await;
        assert!(ctx.scopes.is_empty());
    }

    #[tokio::test]
    async fn check_policy_scoped_round_trips_through_authorize_with_scopes() {
        let state = crate::AppState::detached();
        state
            .policy_registry()
            .register_policy::<Note, _>(AdminOrOwnerPolicy);
        let session = session_with(Some("42"), None); // owner
        let n = Note { author_id: 42 };
        __check_policy_scoped::<Note>(&state, &session, None, "update", &n)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn check_policy_create_payload_scoped_threads_scopes() {
        struct ScopedCreatePolicy;
        impl Policy<Note> for ScopedCreatePolicy {
            fn can_create_payload<'a>(
                &'a self,
                ctx: &'a PolicyContext,
                _payload: &'a serde_json::Value,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move { ctx.has_scope("posts:write") })
            }
        }

        let state =
            crate::AppState::detached().with_forbidden_response(ForbiddenResponse::Forbidden403);
        state
            .policy_registry()
            .register_policy::<Note, _>(ScopedCreatePolicy);
        let session = session_with(None, None);
        let payload = serde_json::json!({"title": "Hello"});
        let scopes = crate::auth::ApiTokenScopes(vec!["posts:write".to_owned()]);

        __check_policy_create_payload_scoped::<Note>(&state, &session, Some(&scopes), &payload)
            .await
            .expect("scope grants create");

        let err = __check_policy_create_payload_scoped::<Note>(&state, &session, None, &payload)
            .await
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn check_policy_create_payload_scoped_returns_500_when_no_policy() {
        let state = crate::AppState::detached();
        let session = session_with(None, None);
        let err = __check_policy_create_payload_scoped::<Note>(
            &state,
            &session,
            None,
            &serde_json::json!({}),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
