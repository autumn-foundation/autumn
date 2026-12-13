//! Hooks, backends, extensions and migrations on `AppBuilder`.

use std::any::{Any, TypeId};
use std::future::Future;
use std::sync::Arc;

#[cfg(feature = "db")]
use crate::migrate;
#[cfg(feature = "mail")]
use crate::state::AppState;

use super::{ApiVersion, AppBuilder};

impl AppBuilder {
    /// Register an async shutdown hook that runs during graceful shutdown.
    ///
    /// Hooks execute in reverse registration order so later-added runtimes
    /// shut down before earlier infrastructure they might depend on.
    #[must_use]
    pub fn on_shutdown<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.shutdown_hooks.push(Box::new(move || Box::pin(hook())));
        self
    }

    /// Register a single API version. If a version with the same name already exists, it is updated.
    #[must_use]
    pub fn api_version(mut self, version: ApiVersion) -> Self {
        if let Some(pos) = self
            .api_versions
            .iter()
            .position(|v| v.version == version.version)
        {
            self.api_versions[pos] = version;
        } else {
            self.api_versions.push(version);
        }
        self
    }

    /// Register multiple API versions, replacing duplicates.
    #[must_use]
    pub fn api_versions(mut self, versions: impl IntoIterator<Item = ApiVersion>) -> Self {
        for version in versions {
            if let Some(pos) = self
                .api_versions
                .iter()
                .position(|v| v.version == version.version)
            {
                self.api_versions[pos] = version;
            } else {
                self.api_versions.push(version);
            }
        }
        self
    }

    /// Enable **user impersonation** for this app, gated by `gate`.
    ///
    /// Impersonation is default-deny: without this call (or
    /// `AdminPlugin::with_impersonation`, which does it for you)
    /// [`begin_impersonation`](crate::auth::impersonation::begin_impersonation)
    /// refuses every attempt with `403`. It also requires an audit sink — see
    /// [`with_audit_sink`](Self::with_audit_sink).
    ///
    /// ```rust,no_run
    /// use autumn_web::auth::impersonation::ImpersonationGate;
    ///
    /// # fn wire(app: autumn_web::app::AppBuilder) -> autumn_web::app::AppBuilder {
    /// app.impersonation_gate(ImpersonationGate::allow_roles(["admin"]))
    /// # }
    /// ```
    #[must_use]
    pub fn impersonation_gate(self, gate: crate::auth::impersonation::ImpersonationGate) -> Self {
        self.state_initializer(move |state| {
            // Surface a self-destructive `[auth].session_key` at boot rather
            // than at the first impersonation attempt, which refuses outright.
            let auth_key = state.auth_session_key();
            if crate::auth::impersonation::is_reserved_session_key(auth_key) {
                tracing::error!(
                    auth_session_key = %auth_key,
                    "impersonation is enabled but `auth.session_key` collides with a key the \
                     impersonation record reserves; every attempt will be refused"
                );
            }
            state.insert_extension(gate);
        })
    }

    /// Run `hook` after each stored session-id rotation.
    ///
    /// Use it to move state keyed by the session id (such as a tracked-session
    /// row) to the new id. Hooks run after the new session is saved and are
    /// skipped for a destroyed session. See
    /// [`SessionRotationHooks`](crate::session::SessionRotationHooks).
    #[must_use]
    pub fn on_session_rotation<F, Fut>(self, hook: F) -> Self
    where
        F: Fn(crate::session::SessionRotation) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), crate::session::SessionRotationError>> + Send + 'static,
    {
        self.state_initializer(move |state| state.session_rotation_hooks().register(hook))
    }

    /// Store or replace a typed builder extension.
    ///
    /// External crates use this to accumulate configuration across fluent
    /// extension-trait calls without Autumn needing to know the concrete type.
    #[must_use]
    pub fn with_extension<T>(mut self, value: T) -> Self
    where
        T: Any + Send + 'static,
    {
        self.extensions.insert(TypeId::of::<T>(), Box::new(value));
        self
    }

    /// Mutate a typed builder extension, inserting a default value first when
    /// the extension has not been registered yet.
    ///
    /// # Panics
    ///
    /// Panics if the internal extension type map is corrupted and the value
    /// stored under `T`'s [`TypeId`] cannot be downcast back to `T`.
    #[must_use]
    pub fn update_extension<T, Init, Update>(mut self, init: Init, update: Update) -> Self
    where
        T: Any + Send + 'static,
        Init: FnOnce() -> T,
        Update: FnOnce(&mut T),
    {
        let type_id = TypeId::of::<T>();
        let entry = self
            .extensions
            .entry(type_id)
            .or_insert_with(|| Box::new(init()));
        let typed = entry
            .downcast_mut::<T>()
            .expect("extension type map corrupted");
        update(typed);
        self
    }

    /// Borrow a typed builder extension if it has been registered.
    #[must_use]
    pub fn extension<T>(&self) -> Option<&T>
    where
        T: Any + Send + 'static,
    {
        self.extensions.get(&TypeId::of::<T>())?.downcast_ref::<T>()
    }

    #[cfg(feature = "mail")]
    #[must_use]
    pub fn with_mail_interceptor(
        mut self,
        interceptor: impl crate::interceptor::MailInterceptor,
    ) -> Self {
        self.mail_interceptor = Some(Arc::new(interceptor));
        self
    }

    #[must_use]
    pub fn with_job_interceptor(
        mut self,
        interceptor: impl crate::interceptor::JobInterceptor,
    ) -> Self {
        self.job_interceptor = Some(Arc::new(interceptor));
        self
    }

    #[cfg(feature = "db")]
    #[must_use]
    pub fn with_db_interceptor(
        mut self,
        interceptor: impl crate::interceptor::DbConnectionInterceptor,
    ) -> Self {
        self.db_interceptor = Some(Arc::new(interceptor));
        self
    }

    #[cfg(feature = "ws")]
    #[must_use]
    pub fn with_channels_interceptor(
        mut self,
        interceptor: impl crate::interceptor::ChannelsInterceptor,
    ) -> Self {
        self.channels_interceptor = Some(Arc::new(interceptor));
        self
    }

    #[cfg(feature = "oauth2")]
    #[must_use]
    pub fn with_http_interceptor(
        mut self,
        interceptor: impl crate::interceptor::HttpInterceptor,
    ) -> Self {
        self.http_interceptor = Some(Arc::new(interceptor));
        self
    }

    /// Register a pre-loaded i18n translation bundle.
    ///
    /// Most apps prefer [`Self::i18n_auto`] which loads from the
    /// `i18n/` directory using the configured `[i18n]` block. Use this
    /// directly when you need to construct a [`Bundle`](crate::i18n::Bundle)
    /// from non-filesystem sources (in-memory tests, embedded `.ftl` files,
    /// translation-management-system clients, etc.).
    #[cfg(feature = "i18n")]
    #[must_use]
    pub fn i18n(mut self, bundle: crate::i18n::Bundle) -> Self {
        self.i18n_bundle = Some(Arc::new(bundle));
        self.i18n_auto_load = false;
        self
    }

    /// Auto-load the i18n translation bundle from the configured directory
    /// (`i18n/` by default), reading the `[i18n]` block from the active
    /// [`AutumnConfig`](crate::config::AutumnConfig).
    ///
    /// Fails fast during [`Self::run`] if the configured default locale's file is
    /// missing — the spec calls out this as the desired behaviour: a
    /// half-localized app is worse than a clearly-broken one. The error
    /// path here panics with the typed [`LoadError`](crate::i18n::LoadError)
    /// formatted as a string so it surfaces in the same banner as other
    /// fatal startup errors.
    ///
    /// # Panics
    ///
    /// Panics when configuration cannot be loaded, the configured i18n
    /// directory is unreadable, or the default locale bundle is missing or
    /// invalid.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    ///
    /// #[get("/")]
    /// async fn index() -> &'static str { "ok" }
    ///
    /// #[autumn_web::main]
    /// async fn main() {
    ///     # #[cfg(feature = "i18n")]
    ///     autumn_web::app()
    ///         .i18n_auto()
    ///         .routes(routes![index])
    ///         .run()
    ///         .await;
    /// }
    /// ```
    #[cfg(feature = "i18n")]
    #[must_use]
    pub fn i18n_auto(mut self) -> Self {
        self.i18n_bundle = None;
        self.i18n_auto_load = true;
        self
    }

    // ── Tier-1 subsystem replacement hooks ─────────────────────
    //
    // Each `with_*` method swaps a framework-default subsystem for a user-provided
    // trait impl. Plugins call these from `build()` to ship a subsystem. See
    // `docs/guides/extensibility.md`.

    /// Install a custom [`ConfigLoader`](crate::config::ConfigLoader),
    /// replacing the default TOML + env loader.
    ///
    /// Useful when your config lives somewhere other than `autumn.toml` —
    /// AWS Secrets Manager, Vault, a JSON file, an HTTP fetch, etc. Emits a
    /// `tracing::warn!` if a loader was already installed.
    #[must_use]
    pub fn with_config_loader<L>(mut self, loader: L) -> Self
    where
        L: crate::config::ConfigLoader,
    {
        if self.config_loader_factory.is_some() {
            tracing::warn!(
                "config loader replaced; the previously-installed loader was overwritten"
            );
        }
        self.config_loader_factory = Some(Box::new(move || {
            Box::pin(async move { loader.load().await })
        }));
        self
    }

    /// Install a custom [`crate::db::DatabasePoolProvider`],
    /// replacing the default `deadpool + diesel-async` pool factory.
    ///
    /// Useful for adding metrics/circuit-breaker wrappers, switching to a
    /// per-shard pool, or driving a non-default backend at the same
    /// `Pool<AsyncPgConnection>` interface. Emits a `tracing::warn!` if a
    /// provider was already installed.
    #[cfg(feature = "db")]
    #[must_use]
    pub fn with_pool_provider<P>(mut self, provider: P) -> Self
    where
        P: crate::db::DatabasePoolProvider,
    {
        if self.pool_provider_factory.is_some() {
            tracing::warn!(
                "database pool provider replaced; the previously-installed provider was overwritten"
            );
        }
        // The provider serves both the control topology and any configured
        // shard topologies; share it between the two captured closures.
        let provider = Arc::new(provider);
        let shard_provider = Arc::clone(&provider);
        self.pool_provider_factory =
            Some(Box::new(move |config: crate::config::DatabaseConfig| {
                Box::pin(async move { provider.create_topology(&config).await })
            }));
        self.shard_provider_factory =
            Some(Box::new(move |config: crate::config::DatabaseConfig| {
                Box::pin(async move {
                    let mut topologies = Vec::with_capacity(config.shards.len());
                    for shard in &config.shards {
                        topologies
                            .push(shard_provider.create_shard_topology(shard, &config).await?);
                    }
                    Ok(topologies)
                })
            }));
        self
    }

    /// Install a custom [`ShardRouter`](crate::sharding::ShardRouter),
    /// replacing the default slot-hash router for `[[database.shards]]`
    /// routing.
    ///
    /// Useful for directory/lookup routing — e.g. a control-plane table
    /// that pins hot tenants to dedicated shards. Custom routers can
    /// still compose with the deterministic hash via
    /// [`ShardSet::slot_for_key`](crate::sharding::ShardSet::slot_for_key)
    /// and
    /// [`ShardSet::shard_for_slot`](crate::sharding::ShardSet::shard_for_slot).
    #[cfg(feature = "db")]
    #[must_use]
    pub fn with_shard_router<R>(mut self, router: R) -> Self
    where
        R: crate::sharding::ShardRouter,
    {
        if self.shard_router.is_some() {
            tracing::warn!(
                "shard router replaced; the previously-installed router was overwritten"
            );
        }
        self.shard_router = Some(Arc::new(router));
        self
    }

    /// Keep fleet slot ownership in `store`, not in the SQL store of the
    /// control database (ADR 0040 §4).
    ///
    /// With `sqlite`, boot uses it for `[database.fleet.ownership]`, and calls its
    /// [`ensure_schema`](crate::db::fleet_ownership::SlotOwnershipStore::ensure_schema)
    /// first. An engine plugin gets it from
    /// [`fleet::ownership_store`](crate::fleet::ownership_store). Every host of
    /// a fleet must use the same store.
    #[cfg(feature = "db")]
    #[must_use]
    pub fn fleet_ownership_store<S>(self, store: S) -> Self
    where
        S: crate::db::fleet_ownership::SlotOwnershipStore,
    {
        let store: Arc<dyn crate::db::fleet_ownership::SlotOwnershipStore> = Arc::new(store);
        self.state_initializer(move |state| crate::fleet::install_ownership_store(state, store))
    }

    /// Route tenants through the control-plane `_autumn_shard_directory` table
    /// via a [`DirectoryShardRouter`](crate::sharding::DirectoryShardRouter).
    ///
    /// The router is bound to the control primary pool at build time. Tenants
    /// with a directory row are pinned to the named shard; everyone else falls
    /// back to the slot-hash router. Apply the framework migrations to the
    /// control database (`autumn migrate`) so `_autumn_shard_directory` exists.
    ///
    /// An explicit [`with_shard_router`](Self::with_shard_router) takes
    /// precedence over this flag.
    #[cfg(feature = "db")]
    #[must_use]
    pub const fn with_directory_shard_router(mut self) -> Self {
        self.directory_shard_router = true;
        self
    }

    /// Install a custom [`TelemetryProvider`](crate::telemetry::TelemetryProvider),
    /// replacing the default `tracing-subscriber + OTLP` initializer.
    ///
    /// Useful for shipping a Datadog tracer, Honeycomb beeline, Sentry
    /// integration, or any other observability backend. Emits a
    /// `tracing::warn!` if a provider was already installed.
    #[must_use]
    pub fn with_telemetry_provider<T>(mut self, provider: T) -> Self
    where
        T: crate::telemetry::TelemetryProvider,
    {
        if self.telemetry_provider.is_some() {
            tracing::warn!(
                "telemetry provider replaced; the previously-installed provider was overwritten"
            );
        }
        self.telemetry_provider = Some(Box::new(provider));
        self
    }

    /// Install a custom [`SessionStore`](crate::session::SessionStore),
    /// bypassing the config-driven `memory`/`redis` backend selection.
    ///
    /// Useful for backing sessions with a database, encrypted cookie store,
    /// or enterprise SSO bridge. Emits a `tracing::warn!` if a store was
    /// already installed.
    #[must_use]
    pub fn with_session_store<S>(mut self, store: S) -> Self
    where
        S: crate::session::SessionStore,
    {
        if self.session_store.is_some() {
            tracing::warn!(
                "session store replaced; the previously-installed store was overwritten"
            );
        }
        self.session_store = Some(Arc::new(store));
        self
    }

    /// Install a custom [`ChannelsBackend`](crate::channels::ChannelsBackend),
    /// bypassing the config-driven `in_process`/`redis` backend selection.
    ///
    /// Useful for NATS, Postgres `LISTEN/NOTIFY`, test harnesses, or a
    /// sharded pub/sub fabric. Emits a `tracing::warn!` if a backend was
    /// already installed.
    #[cfg(feature = "ws")]
    #[must_use]
    pub fn with_channels_backend<B>(mut self, backend: B) -> Self
    where
        B: crate::channels::ChannelsBackend,
    {
        if self.channels_backend.is_some() {
            tracing::warn!(
                "channels backend replaced; the previously-installed backend was overwritten"
            );
        }
        self.channels_backend = Some(Arc::new(backend));
        self
    }

    /// Install a custom [`BlobStore`](crate::storage::BlobStore),
    /// bypassing the config-driven `local`/`s3` backend selection.
    ///
    /// The typical use case is the `autumn-storage-s3` plugin:
    ///
    /// ```rust,ignore
    /// use autumn_storage_s3::S3BlobStore;
    ///
    /// # async fn example() {
    /// let config = autumn_web::config::TomlEnvConfigLoader::new()
    ///     .load().await.unwrap();
    /// let store = S3BlobStore::from_config(&config.storage.s3)
    ///     .await.unwrap();
    /// autumn_web::app()
    ///     .with_blob_store(store)
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    ///
    /// Emits a `tracing::warn!` if a store was already installed (last
    /// call wins).
    ///
    /// # Note on `LocalBlobStore`
    ///
    /// **Do not** pass a [`LocalBlobStore`](crate::storage::LocalBlobStore)
    /// here. The local backend requires the framework to mount a `/_blobs`
    /// serving route (for HMAC-signed presigned URLs); that route is only
    /// wired up when the store is provisioned through the config-driven path
    /// (`backend = "local"` in `autumn.toml`). Calling
    /// `.with_blob_store(LocalBlobStore::new(...))` will silently succeed but
    /// presigned URLs will return 404. Use the `[storage]` config section for
    /// local storage.
    #[cfg(feature = "storage")]
    #[must_use]
    pub fn with_blob_store<B>(mut self, store: B) -> Self
    where
        B: crate::storage::BlobStore,
    {
        if self.blob_store.is_some() {
            tracing::warn!("blob store replaced; the previously-installed store was overwritten");
        }
        self.blob_store = Some(std::sync::Arc::new(store));
        self
    }

    /// Register a shared cache backend for the application.
    ///
    /// Once registered, `#[cached]` functions will use this backend as their
    /// primary store (falling back to their per-function Moka cache only if the
    /// global backend is absent). `CacheResponseLayer::from_app` returns a layer
    /// wired to this same backend.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use autumn_cache_redis::RedisCache;
    ///
    /// let cache = RedisCache::connect("redis://redis:6379", "myapp:cache").await?;
    /// autumn_web::app()
    ///     .with_cache_backend(cache)
    ///     .run()
    ///     .await;
    /// ```
    #[must_use]
    pub fn with_cache_backend<C: crate::cache::Cache>(mut self, cache: C) -> Self {
        if self.cache_backend.is_some() {
            tracing::warn!(
                "cache backend replaced; the previously-installed backend was overwritten"
            );
        }
        self.cache_backend = Some(Arc::new(cache) as Arc<dyn crate::cache::Cache>);
        self
    }

    /// Provide the key/value seam an `#[edge]` handler reads at the origin
    /// (issue #1790).
    ///
    /// An `#[edge(needs(kv))]` handler takes an
    /// [`EdgeCache`](autumn_edge::EdgeCache) extractor. At the edge the capsule
    /// runtime injects that handle per request; at the origin this method does,
    /// installing it as an app-wide extension layer so the *same handler
    /// source* serves from both substrates. Without it the extractor declines
    /// with an actionable `500` naming this call.
    ///
    /// Most apps pass [`CacheEdgeKv`](crate::CacheEdgeKv) over the cache they
    /// already run, so anything the origin publishes with
    /// [`cache::insert_cached`](crate::cache::insert_cached) is visible to the
    /// edge lane; any other [`EdgeKv`](autumn_edge::EdgeKv) works just as well.
    ///
    /// # Not a database
    ///
    /// The seam is a non-authoritative, read-only replica (ADR-0004 category
    /// 2): a miss is always a legal answer and staleness is expected. Routes
    /// whose correctness depends on a fresh, authoritative read belong on the
    /// origin — see [`edge_support`](crate::edge_support).
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use autumn_web::CacheEdgeKv;
    /// use autumn_web::cache::{Cache, MokaCache};
    /// use autumn_web::edge::EdgeKv;
    /// use autumn_web::prelude::*;
    ///
    /// # #[get("/health")] async fn health() -> &'static str { "ok" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// let cache = Arc::new(MokaCache::new(1_024, None)) as Arc<dyn Cache>;
    ///
    /// autumn_web::app()
    ///     .routes(routes![health])
    ///     .with_edge_kv(Arc::new(CacheEdgeKv::new(cache)) as Arc<dyn EdgeKv>)
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[cfg(feature = "edge")]
    #[must_use]
    pub fn with_edge_kv(self, kv: Arc<dyn autumn_edge::EdgeKv>) -> Self {
        // `EdgeCache::layer` returns an `axum::Extension`, which is already a
        // `tower::Layer`, so the injection type stays private to `autumn-edge`.
        self.layer(autumn_edge::EdgeCache::layer(kv))
    }

    /// Install an arbitrary host-side edge identity source.
    ///
    /// The provider remains in the native application graph; capsules receive
    /// only the resulting [`EdgeIdentity`](crate::edge_support::EdgeIdentity).
    #[cfg(feature = "edge")]
    #[must_use]
    pub fn with_edge_identity_provider<P>(self, provider: P) -> Self
    where
        P: crate::edge_support::EdgeIdentityProvider,
    {
        self.layer(crate::edge_support::EdgeIdentityLayer::new(provider))
    }

    /// Register an [`ErrorReporter`](crate::reporting::ErrorReporter) for
    /// unhandled panics and 5xx responses.
    ///
    /// Reporters receive a structured
    /// [`ErrorEvent`](crate::reporting::ErrorEvent) for every caught handler
    /// panic and every server-error response, carrying request context (route,
    /// method, request id, status) and — for panics — the panic payload and a
    /// backtrace (when `RUST_BACKTRACE` is set). Call this multiple times to
    /// chain reporters; each receives every event. When none are registered,
    /// the built-in [`LogReporter`](crate::reporting::LogReporter) is used.
    ///
    /// Mirrors [`with_blob_store`](Self::with_blob_store) /
    /// [`with_cache_backend`](Self::with_cache_backend).
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::reporting::{ErrorEvent, ErrorReporter, ReportFuture};
    ///
    /// struct MyReporter;
    /// impl ErrorReporter for MyReporter {
    ///     fn report<'a>(&'a self, event: &'a ErrorEvent) -> ReportFuture<'a> {
    ///         Box::pin(async move { eprintln!("error: {} {}", event.status, event.message); })
    ///     }
    /// }
    ///
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .with_error_reporter(MyReporter)
    /// #   .routes(vec![])
    /// #   ;
    /// # }
    /// ```
    #[cfg(feature = "error-reporting")]
    #[must_use]
    pub fn with_error_reporter<R: crate::reporting::ErrorReporter>(mut self, reporter: R) -> Self {
        self.error_reporters
            .push(Arc::new(reporter) as Arc<dyn crate::reporting::ErrorReporter>);
        self
    }

    #[cfg(feature = "alerts")]
    /// Register an operator-alert delivery channel.
    ///
    /// Alerts for the built-in conditions (dead-lettered jobs, Down health
    /// indicators, 5xx-rate spikes, scheduled-task failures) are delivered to
    /// every registered [`AlertChannel`](crate::alerts::AlertChannel) **plus**
    /// the built-in mail/webhook channels derived from `[alerts]` config.
    ///
    /// This is the extension seam for additional transports (`PagerDuty`, Slack,
    /// Discord — follow-up #1630): implement
    /// [`AlertChannel`](crate::alerts::AlertChannel) and register it here. The
    /// framework core never changes. Most apps need no code at all — configuring
    /// an `email` and/or `webhook_url` under `[alerts]` is sufficient.
    ///
    /// ```rust,no_run
    /// use autumn_web::alerts::{Alert, AlertChannel, AlertDeliveryError, AlertDeliveryFuture};
    ///
    /// struct PagerDuty;
    /// impl AlertChannel for PagerDuty {
    ///     fn name(&self) -> &'static str { "pagerduty" }
    ///     fn deliver<'a>(&'a self, alert: &'a Alert) -> AlertDeliveryFuture<'a> {
    ///         Box::pin(async move {
    ///             let _ = (&alert.dedup_key, alert.severity);
    ///             Ok::<(), AlertDeliveryError>(())
    ///         })
    ///     }
    /// }
    ///
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .with_alert_channel(PagerDuty)
    /// #   .routes(vec![])
    /// #   ;
    /// # }
    /// ```
    #[must_use]
    pub fn with_alert_channel<C: crate::alerts::AlertChannel>(mut self, channel: C) -> Self {
        self.alert_channels
            .push(Arc::new(channel) as Arc<dyn crate::alerts::AlertChannel>);
        self
    }

    #[cfg(feature = "feature-flags")]
    /// Register a [`FlagStore`](crate::feature_flags::FlagStore) backend for
    /// feature-flag evaluation.
    ///
    /// After registration, the [`Flags`](crate::feature_flags::Flags) extractor
    /// and `#[feature_flag]` macro are available in route handlers. Without a
    /// registered store, both return `500 Internal Server Error`.
    ///
    /// For tests use [`InMemoryFlagStore`](crate::feature_flags::InMemoryFlagStore);
    /// in production use the Postgres-backed
    /// `autumn_web::feature_flags::pg::PgFlagStore`.
    ///
    /// When the app installs the service, it calls
    /// [`FlagStore::preload`](crate::feature_flags::FlagStore::preload) once and
    /// waits up to 10 seconds for it, before job workers, startup hooks and
    /// requests. A failed preload logs a warning; it does not stop startup.
    ///
    /// # Sharing the store with the poll listener
    ///
    /// When using `PgFlagStore` in a multi-replica deployment, pass an `Arc`
    /// clone so the app service and the poll listener share the **same** snapshot:
    ///
    /// ```rust,ignore
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use autumn_web::feature_flags::pg::PgFlagStore;
    ///
    /// // `None` when no primary target is set, or it is not Postgres.
    /// let store = Arc::new(
    ///     PgFlagStore::from_database_config(&config.database).expect("a Postgres target"),
    /// );
    /// PgFlagStore::spawn_poll_listener(Arc::clone(&store), Duration::from_secs(1));
    /// autumn_web::app()
    ///     .with_flag_store(Arc::clone(&store))
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// `Arc<PgFlagStore>` implements `FlagStore`, so the same `Arc` is
    /// accepted directly without creating a separate snapshot.
    ///
    /// # Basic example
    ///
    /// ```rust,ignore
    /// use autumn_web::feature_flags::InMemoryFlagStore;
    /// use std::sync::Arc;
    ///
    /// autumn_web::app()
    ///     .with_flag_store(InMemoryFlagStore::new())
    ///     .run()
    ///     .await;
    /// ```
    #[must_use]
    pub fn with_flag_store<S>(self, store: S) -> Self
    where
        S: crate::feature_flags::FlagStore,
    {
        let service = crate::feature_flags::FeatureFlagService::new(Arc::new(store) as Arc<_>);
        self.with_flag_service(service)
    }

    #[cfg(feature = "feature-flags")]
    /// Register a configured [`FeatureFlagService`](crate::feature_flags::FeatureFlagService),
    /// for example one with declared defaults.
    ///
    /// Like [`with_flag_store`](Self::with_flag_store), it preloads the store
    /// at startup.
    ///
    /// ```rust,ignore
    /// use autumn_web::feature_flags::{FeatureFlagService, InMemoryFlagStore};
    /// use std::sync::Arc;
    ///
    /// let flags = FeatureFlagService::new(Arc::new(InMemoryFlagStore::new()))
    ///     .with_default("checkout_v2", true);
    /// autumn_web::app().with_flag_service(flags).run().await;
    /// ```
    #[must_use]
    pub fn with_flag_service(self, service: crate::feature_flags::FeatureFlagService) -> Self {
        self.state_initializer(move |state| {
            // Load flags before anything that reads them runs (#3063).
            crate::feature_flags::preload_blocking(&service, crate::feature_flags::PRELOAD_WAIT);
            state.insert_extension(service);
        })
    }

    #[cfg(feature = "feature-flags")]
    /// Register a feature-flag store with a group-membership resolver.
    ///
    /// The resolver is called during flag evaluation to check whether an actor
    /// belongs to a named group listed in a flag's `group_allowlist`. Without
    /// registering a resolver, group gates are silently ignored.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use autumn_web::feature_flags::{InMemoryFlagStore, GroupResolver};
    /// use std::sync::Arc;
    ///
    /// let resolver: GroupResolver = Arc::new(|actor_id, group| {
    ///     group == "staff" && actor_id.starts_with("staff:")
    /// });
    ///
    /// autumn_web::app()
    ///     .with_flag_store_and_resolver(InMemoryFlagStore::new(), resolver)
    ///     .run()
    ///     .await;
    /// ```
    #[must_use]
    pub fn with_flag_store_and_resolver<S>(
        self,
        store: S,
        resolver: crate::feature_flags::GroupResolver,
    ) -> Self
    where
        S: crate::feature_flags::FlagStore,
    {
        let service = crate::feature_flags::FeatureFlagService::new(Arc::new(store) as Arc<_>)
            .with_group_resolver(resolver);
        self.with_flag_service(service)
    }

    #[cfg(feature = "experiments")]
    /// Register an experiment store, enabling the [`Experiments`] extractor.
    ///
    /// Wrap any [`ExperimentStore`] implementation. Use [`InMemoryExperimentStore`]
    /// for development and tests; use
    /// [`pg::PgExperimentStore`](crate::experiments::pg::PgExperimentStore)
    /// for production against the `autumn_experiments` tables.
    ///
    /// # Production example (Postgres-backed)
    ///
    /// ```rust,ignore
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use autumn_web::experiments::pg::PgExperimentStore;
    ///
    /// // `None` when no primary target is set, or it is not Postgres.
    /// let store = Arc::new(
    ///     PgExperimentStore::from_database_config(&config.database).expect("a Postgres target"),
    /// );
    /// PgExperimentStore::spawn_poll_listener(Arc::clone(&store), Duration::from_secs(5));
    /// autumn_web::app()
    ///     .with_experiment_store(Arc::clone(&store))
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// # Development / test example
    ///
    /// ```rust,ignore
    /// use autumn_web::experiments::InMemoryExperimentStore;
    ///
    /// autumn_web::app()
    ///     .with_experiment_store(InMemoryExperimentStore::new())
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// [`Experiments`]: crate::experiments::Experiments
    /// [`ExperimentStore`]: crate::experiments::ExperimentStore
    /// [`InMemoryExperimentStore`]: crate::experiments::InMemoryExperimentStore
    ///
    /// When the app installs the service, it calls
    /// [`ExperimentStore::preload`](crate::experiments::ExperimentStore::preload) once and waits up to 10 seconds for it,
    /// before job workers, startup hooks and requests. A failed preload logs a
    /// warning; it does not stop startup.
    #[must_use]
    pub fn with_experiment_store<S>(self, store: S) -> Self
    where
        S: crate::experiments::ExperimentStore,
    {
        let service = crate::experiments::ExperimentService::new(Arc::new(store) as Arc<_>);
        self.state_initializer(move |state| {
            crate::experiments::preload_blocking(&service, crate::feature_flags::PRELOAD_WAIT);
            state.insert_extension(service);
        })
    }

    /// Register a notification store, overriding the default resolution used
    /// by the [`Notifications`] extractor.
    ///
    /// Without this call the extractor resolves its store automatically: the
    /// database-backed [`DbNotificationStore`] when a pool is configured (the
    /// `notifications` table is scaffolded by `autumn generate
    /// notifications`), the process-local
    /// [`MemoryNotificationStore`](crate::notifications::MemoryNotificationStore)
    /// otherwise. Register a store explicitly to plug in a custom backend.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use autumn_web::notifications::MemoryNotificationStore;
    ///
    /// autumn_web::app()
    ///     .with_notification_store(MemoryNotificationStore::new())
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// [`Notifications`]: crate::notifications::Notifications
    /// [`DbNotificationStore`]: crate::notifications::DbNotificationStore
    #[must_use]
    pub fn with_notification_store<S>(self, store: S) -> Self
    where
        S: crate::notifications::NotificationStore,
    {
        let service = crate::notifications::Notifications::new(store);
        self.state_initializer(move |state| {
            state.insert_extension(service);
        })
    }

    /// Register a push subscription store, overriding the default resolution
    /// used by the [`WebPush`] extractor.
    ///
    /// Without this call the extractor resolves its store automatically: the
    /// database-backed
    /// [`DbPushSubscriptionStore`](crate::push::DbPushSubscriptionStore) when a
    /// pool is configured (the `push_subscriptions` table is scaffolded by
    /// `autumn generate pwa`), the process-local
    /// [`MemoryPushSubscriptionStore`](crate::push::MemoryPushSubscriptionStore)
    /// otherwise.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use autumn_web::push::MemoryPushSubscriptionStore;
    ///
    /// autumn_web::app()
    ///     .with_push_subscription_store(MemoryPushSubscriptionStore::new())
    ///     .merge(autumn_web::push::router())
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// [`WebPush`]: crate::push::WebPush
    #[cfg(feature = "push")]
    #[must_use]
    pub fn with_push_subscription_store<S>(self, store: S) -> Self
    where
        S: crate::push::PushSubscriptionStore,
    {
        self.state_initializer(move |state| {
            state.insert_extension(crate::push::WebPush::from_state_with_store(state, store));
        })
    }

    /// Register a fully-built [`WebPush`] service, overriding key, store,
    /// transport, TTL and clock at once.
    ///
    /// This is the registration path for a **custom
    /// [`PushTransport`]** — routing push traffic through your own HTTP stack
    /// or a queue rather than the built-in one — and for supplying a VAPID key
    /// from somewhere `[push] private_key` cannot reach, such as a secrets
    /// manager fetched at boot.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use autumn_web::push::{MemoryPushSubscriptionStore, VapidKey, WebPush};
    ///
    /// let push = WebPush::new(
    ///     MemoryPushSubscriptionStore::new(),
    ///     VapidKey::from_base64url(&fetch_key_from_vault().await?)?,
    ///     "mailto:ops@example.com",
    ///     MyQueueTransport::new(),
    /// );
    ///
    /// autumn_web::app()
    ///     .with_web_push(push)
    ///     .merge(autumn_web::push::router())
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// [`WebPush`]: crate::push::WebPush
    /// [`PushTransport`]: crate::push::PushTransport
    #[cfg(feature = "push")]
    #[must_use]
    pub fn with_web_push(self, push: crate::push::WebPush) -> Self {
        self.state_initializer(move |state| {
            state.insert_extension(push);
        })
    }

    #[cfg(feature = "experiments")]
    /// Register an experiment store with a custom [`ExposureSink`].
    ///
    /// Use when you want to forward exposure events to an analytics pipeline
    /// rather than the default `tracing` log.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use autumn_web::experiments::{InMemoryExperimentStore, NoOpExposureSink};
    /// use std::sync::Arc;
    ///
    /// autumn_web::app()
    ///     .with_experiment_store_and_sink(
    ///         InMemoryExperimentStore::new(),
    ///         Arc::new(NoOpExposureSink),
    ///     )
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// [`ExposureSink`]: crate::experiments::ExposureSink
    #[must_use]
    pub fn with_experiment_store_and_sink<S>(
        self,
        store: S,
        sink: Arc<dyn crate::experiments::ExposureSink>,
    ) -> Self
    where
        S: crate::experiments::ExperimentStore,
    {
        let service = crate::experiments::ExperimentService::new(Arc::new(store) as Arc<_>)
            .with_exposure_sink(sink);
        self.state_initializer(move |state| {
            crate::experiments::preload_blocking(&service, crate::feature_flags::PRELOAD_WAIT);
            state.insert_extension(service);
        })
    }

    /// Register a durable [`MailDeliveryQueue`](crate::mail::MailDeliveryQueue) for
    /// [`Mailer::deliver_later`](crate::mail::Mailer::deliver_later).
    ///
    /// Must be called before [`run`](Self::run). Plugins call this inside their
    /// `apply` implementation to satisfy the production delivery guard without
    /// requiring `mail.allow_in_process_deliver_later_in_production`.
    ///
    /// Use [`Self::with_mail_delivery_queue_factory`] when the queue needs
    /// framework-managed resources (the DB pool, channels, etc.) that only
    /// exist after the [`AppState`] is constructed.
    #[cfg(feature = "mail")]
    #[must_use]
    pub fn with_mail_delivery_queue(
        mut self,
        queue: impl crate::mail::MailDeliveryQueue + 'static,
    ) -> Self {
        let arc: Arc<dyn crate::mail::MailDeliveryQueue> = Arc::new(queue);
        self.mail_delivery_queue_factory = Some(Box::new(move |_state| Ok(arc)));
        self
    }

    /// Register a factory that builds the durable
    /// [`MailDeliveryQueue`](crate::mail::MailDeliveryQueue) from the
    /// fully-built [`AppState`].
    ///
    /// Use this when the queue captures framework-managed resources — for
    /// example a DB-outbox queue that needs the connection pool returned by
    /// [`AppState::pool`]. The factory runs once, immediately before
    /// `install_mailer`, with the live `AppState`. Returning `Err` aborts
    /// startup with the propagated error.
    #[cfg(feature = "mail")]
    #[must_use]
    pub fn with_mail_delivery_queue_factory<F, Q>(mut self, factory: F) -> Self
    where
        F: FnOnce(&AppState) -> crate::AutumnResult<Q> + Send + 'static,
        Q: crate::mail::MailDeliveryQueue + 'static,
    {
        self.mail_delivery_queue_factory = Some(Box::new(move |state| {
            factory(state).map(|q| Arc::new(q) as Arc<dyn crate::mail::MailDeliveryQueue>)
        }));
        self
    }

    /// Register a [`SuppressionStore`](crate::mail::SuppressionStore) used by
    /// List-Unsubscribe sends to skip opted-out recipients and by the default
    /// unsubscribe endpoint to record opt-outs.
    ///
    /// When the `db` feature is enabled and a connection pool is configured, a
    /// Diesel-backed store is auto-wired, so most apps never call this — use it
    /// to plug a custom backend. Mirrors
    /// [`Self::with_mail_delivery_queue`].
    #[cfg(feature = "mail")]
    #[must_use]
    pub fn with_suppression_store(
        mut self,
        store: impl crate::mail::SuppressionStore + 'static,
    ) -> Self {
        self.suppression_store = Some(crate::mail::SuppressionStoreHandle::new(store));
        self
    }

    /// Register a bounce/complaint
    /// [`SuppressionStore`](crate::mail::suppression::SuppressionStore) so
    /// [`Mailer::send`](crate::mail::Mailer::send) skips addresses that have
    /// hard-bounced or complained (issue #1247).
    ///
    /// Zero-config apps need not call this: the framework wires an in-memory
    /// default store automatically. Use this to plug the durable
    /// [`PgSuppressionStore`](crate::mail::suppression::PgSuppressionStore) (or
    /// a custom backend) for multi-instance deploys that must share suppression
    /// across replicas. Mirrors [`Self::with_suppression_store`].
    #[cfg(feature = "mail")]
    #[must_use]
    pub fn with_mail_suppression_store(
        mut self,
        store: impl crate::mail::suppression::SuppressionStore + 'static,
    ) -> Self {
        self.mail_suppression_store =
            Some(crate::mail::suppression::SuppressionStoreHandle::new(store));
        self
    }

    /// Mount the framework's default RFC 8058 one-click unsubscribe endpoint at
    /// `/_autumn/unsubscribe` (`GET` confirmation page + `POST` one-click).
    ///
    /// Opt-in: a plain JSON API never gets an HTML endpoint it didn't ask for.
    /// Requires `mail.unsubscribe_base_url` to be configured. When mounted, the
    /// path is automatically exempted from CSRF and CAPTCHA (mailbox-provider
    /// POSTs carry neither token). To serve a custom unsubscribe page instead,
    /// skip this and register your own route at the path.
    #[cfg(feature = "mail")]
    #[must_use]
    pub const fn mount_unsubscribe_endpoint(mut self) -> Self {
        self.mount_unsubscribe_endpoint = true;
        self
    }

    /// Register an inbound mail router that creates webhook HTTP endpoints and
    /// dispatches parsed [`InboundEmail`](crate::inbound_mail::InboundEmail)
    /// values to registered handlers.
    ///
    /// Calling this method twice replaces the previously registered router.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use autumn_web::inbound_mail::{
    ///     InboundMailRouter, InboundMailEndpointConfig,
    ///     InboundMailHandlerInfo, ProcessingMode, RecipientPattern,
    /// };
    ///
    /// autumn_web::app()
    ///     .inbound_mail_router(
    ///         InboundMailRouter::new()
    ///             .endpoint(InboundMailEndpointConfig::mailgun("/inbound/mailgun", "key"))
    ///             .handler(InboundMailHandlerInfo {
    ///                 name: "support",
    ///                 pattern: RecipientPattern::Exact("support@company.com".to_string()),
    ///                 processing: ProcessingMode::Background,
    ///                 handler: handle_support,
    ///             })
    ///     )
    ///     .routes(routes![...])
    ///     .run()
    ///     .await;
    /// ```
    #[cfg(feature = "inbound-mail")]
    #[must_use]
    pub fn inbound_mail_router(mut self, router: crate::inbound_mail::InboundMailRouter) -> Self {
        self.inbound_mail_router = Some(Arc::new(router));
        self
    }

    /// Register mail template previews for the dev mail preview UI.
    ///
    /// Pair this with `#[mailer_preview]` and `mail_previews![...]`.
    #[cfg(feature = "mail")]
    #[must_use]
    pub fn mail_previews(
        mut self,
        previews: impl IntoIterator<Item = crate::mail::MailPreview>,
    ) -> Self {
        self.mail_previews.extend(previews);
        self
    }

    /// Register the widget story gallery served at `/_stories` (#1526).
    ///
    /// Routes mount only when the resolved config has `[stories] enabled =
    /// true` (off by default, opt-in per profile). Start from
    /// [`StoryGallery::builtin`](crate::stories::StoryGallery::builtin) for
    /// the framework widget set and
    /// [`extend`](crate::stories::StoryGallery::extend) it with your app's
    /// own `story!{...}` entries. See `docs/guide/stories.md`.
    ///
    /// Each call adds to the gallery (#3400), so a plugin can add its own
    /// stories. Start a plugin gallery from
    /// [`StoryGallery::new`](crate::stories::StoryGallery::new), not
    /// `builtin`. If two stories have the same slug, the app panics at
    /// startup.
    #[cfg(feature = "maud")]
    #[must_use]
    pub fn with_story_gallery(mut self, gallery: crate::stories::StoryGallery) -> Self {
        self.story_gallery = Some(match self.story_gallery.take() {
            Some(existing) => existing.merge(gallery),
            None => gallery,
        });
        self
    }

    /// Install a [`WidgetPack`](crate::widget_pack::WidgetPack) (#3400).
    ///
    /// Call this from [`Plugin::build`](crate::plugin::Plugin::build). It
    /// serves the pack [`PluginAssets`](crate::assets::PluginAssets) bundle
    /// (see [`plugin_assets`](Self::plugin_assets)) and adds the pack stories
    /// and asset links to the story gallery (see
    /// [`with_story_gallery`](Self::with_story_gallery)). If you install a
    /// pack two times, the second install does nothing.
    ///
    /// # Panics
    ///
    /// Panics when a different pack with the same name is already
    /// installed: a pack with a different asset bundle.
    ///
    /// ```rust
    /// use autumn_web::app::AppBuilder;
    /// use autumn_web::plugin::Plugin;
    /// use autumn_web::widget_pack::WidgetPack;
    ///
    /// struct SwatchPlugin;
    ///
    /// impl Plugin for SwatchPlugin {
    ///     fn build(self, app: AppBuilder) -> AppBuilder {
    ///         app.widget_pack(WidgetPack::new("swatch"))
    ///     }
    /// }
    /// ```
    #[cfg(feature = "maud")]
    #[must_use]
    pub fn widget_pack(mut self, pack: crate::widget_pack::WidgetPack) -> Self {
        if let Some((_, assets)) = self
            .widget_packs
            .iter()
            .find(|(name, _)| *name == pack.name())
        {
            let same = match (assets, pack.asset_bundle()) {
                (Some(a), Some(b)) => std::ptr::eq(*a, b),
                (None, None) => true,
                _ => false,
            };
            assert!(
                same,
                "two different widget packs use the name `{}`; each pack needs its own name",
                pack.name()
            );
            return self;
        }
        self.widget_packs.push((pack.name(), pack.asset_bundle()));
        if let Some(assets) = pack.asset_bundle() {
            self = self.plugin_assets(assets);
        }
        self.with_story_gallery(pack.into_gallery())
    }

    /// Register an additional audit sink for structured audit events.
    ///
    /// Multiple calls accumulate sinks. Logged events are fanned out to all
    /// configured sinks.
    #[must_use]
    pub fn with_audit_sink<S>(mut self, sink: S) -> Self
    where
        S: crate::audit::AuditSink,
    {
        let logger = self
            .audit_logger
            .take()
            .map_or_else(crate::audit::AuditLogger::new, |logger| (*logger).clone())
            .with_sink(Arc::new(sink));
        self.audit_logger = Some(Arc::new(logger));
        self
    }

    /// Register a [`Policy`](crate::authorization::Policy)
    /// implementation for resource type `R`.
    ///
    /// Multiple policies per resource are not supported: registering
    /// `R` twice causes a startup-time panic with a clear error
    /// message.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use autumn_web::authorization::{Policy, PolicyContext};
    ///
    /// #[derive(Default)]
    /// struct PostPolicy;
    /// impl Policy<Post> for PostPolicy { /* ... */ }
    ///
    /// autumn_web::app()
    ///     .routes(routes![...])
    ///     .policy::<Post, _>(PostPolicy)
    ///     .run()
    ///     .await;
    /// ```
    #[must_use]
    pub fn policy<R, P>(mut self, policy: P) -> Self
    where
        R: Send + Sync + 'static,
        P: crate::authorization::Policy<R>,
    {
        self.policy_registrations.push(Box::new(move |registry| {
            registry.register_policy::<R, _>(policy);
        }));
        self
    }

    /// Register a [`Scope`](crate::authorization::Scope) implementation
    /// for resource type `R`. The scope filters list endpoints
    /// (`GET /<api>` for `#[repository(api = "...", scope = ...)]`)
    /// to records the current user is allowed to read.
    ///
    /// Default impls return an empty list so a missing scope opt-in
    /// fails closed.
    #[must_use]
    pub fn scope<R, S>(mut self, scope: S) -> Self
    where
        R: Send + Sync + 'static,
        S: crate::authorization::Scope<R>,
    {
        self.policy_registrations.push(Box::new(move |registry| {
            registry.register_scope::<R, _>(scope);
        }));
        self
    }

    /// Apply a [`Plugin`](crate::plugin::Plugin) to the builder.
    ///
    /// The plugin's [`build`](crate::plugin::Plugin::build) runs exactly once
    /// per [`AppBuilder`]. Registering two plugins that share a
    /// [`name`](crate::plugin::Plugin::name) is a no-op after the first: the
    /// duplicate emits a `tracing::warn!` and the builder is returned
    /// unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the plugin contract excludes this framework version, or if
    /// [`route_group`](crate::plugin::Plugin::route_group) is blank.
    #[must_use]
    #[track_caller]
    pub fn plugin<P>(mut self, plugin: P) -> Self
    where
        P: crate::plugin::Plugin,
    {
        let name = plugin.name();
        if self.registered_plugins.contains(name.as_ref()) {
            tracing::warn!(
                plugin = name.as_ref(),
                "plugin already registered; skipping duplicate"
            );
            return self;
        }
        if let Some(mut contract) = plugin.contract() {
            Self::enforce_plugin_contract(&contract);
            // Routes are attributed by `Plugin::name()` (default: `type_name`),
            // while a contract names the crate. Carry both so
            // `autumn plugin-check --plugin-name` finds the plugin under either.
            contract.registered_as = Some(name.as_ref().to_owned());
            self.plugin_contracts.push(contract);
        }
        let group = plugin.route_group();
        assert!(
            !group.trim().is_empty(),
            "plugin `{name}`: route_group() must not be blank"
        );
        let name_str = name.into_owned();
        self.registered_plugins.insert(name_str.clone());
        // Restored after `build()` so a nested `plugin()` call does not clear it.
        let outer_plugin = self.current_plugin.replace(name_str);
        let outer_group = self
            .current_group
            .replace(crate::route::RouteGroup::new(group));
        let mut result = plugin.build(self);
        result.current_plugin = outer_plugin;
        result.current_group = outer_group;
        result
    }

    /// Apply a [`Plugins`](crate::plugin::Plugins) bundle (a plugin or tuple
    /// of plugins) to the builder, in declaration order.
    #[must_use]
    pub fn plugins<P>(self, plugins: P) -> Self
    where
        P: crate::plugin::Plugins,
    {
        plugins.apply(self)
    }

    /// Return `true` if a plugin with the given [`Plugin::name`](crate::plugin::Plugin::name)
    /// has already been applied to this builder.
    #[must_use]
    pub fn has_plugin(&self, name: &str) -> bool {
        self.registered_plugins.contains(name)
    }

    /// The compatibility contracts declared by the plugins applied so far
    /// (issue #1601), in registration order.
    ///
    /// A plugin that returns `None` from
    /// [`Plugin::contract`](crate::plugin::Plugin::contract) contributes
    /// nothing here, and a duplicate registration contributes once — the
    /// duplicate is skipped before its contract is read.
    #[must_use]
    pub fn plugin_contracts(&self) -> &[crate::plugin_contract::PluginContract] {
        &self.plugin_contracts
    }

    /// Check one plugin's declared `autumn-web` range against the framework it
    /// is actually compiled into.
    ///
    /// An incompatible pairing **panics** at registration: the plugin is about
    /// to wire itself into an application built on a framework it does not
    /// claim to support, and the whole point of the contract is that this stops
    /// being a silent surprise. The message names both versions and both
    /// remedies.
    ///
    /// A requirement that cannot be parsed only warns. It is the *plugin
    /// author's* typo, and `autumn plugin-check` fails on it in their CI —
    /// hard-failing here would punish an application author for a mistake they
    /// cannot fix.
    ///
    /// # The escape hatch
    ///
    /// The one thing an application author *cannot* fix is a plugin whose
    /// declared range is merely stale — cargo has already proven the two link
    /// one `autumn-web`, so an over-tight literal in somebody else's crate
    /// should not be able to strand a working deployment. Setting
    /// `AUTUMN_PLUGIN_CONTRACT=warn` downgrades the panic to a `tracing::warn!`
    /// carrying the same message. It is named in the panic text itself, so the
    /// person who hits it does not have to find this doc first. Loud-by-default
    /// is the point; unbootable-with-no-recourse is not.
    ///
    /// Note that a **duplicate** registration is skipped before its contract is
    /// read, so enforcement applies to the first plugin registered under a
    /// given name.
    #[track_caller]
    fn enforce_plugin_contract(contract: &crate::plugin_contract::PluginContract) {
        use crate::plugin_contract::{AUTUMN_WEB_VERSION, ContractVerdict, evaluate};

        match evaluate(contract, AUTUMN_WEB_VERSION) {
            ContractVerdict::Compatible | ContractVerdict::Undeclared => {}
            ContractVerdict::Incompatible(err) => {
                if std::env::var("AUTUMN_PLUGIN_CONTRACT").as_deref() == Ok("warn") {
                    tracing::warn!(
                        plugin = contract.plugin.as_str(),
                        "{err}\n  (demoted to a warning by AUTUMN_PLUGIN_CONTRACT=warn)"
                    );
                } else {
                    panic!(
                        "{err}\n  \u{2192} or, to boot anyway while you sort it out, set \
                         AUTUMN_PLUGIN_CONTRACT=warn"
                    );
                }
            }
            ContractVerdict::Unparseable {
                requirement,
                reason,
            } => {
                tracing::warn!(
                    plugin = contract.plugin.as_str(),
                    requirement = requirement.as_str(),
                    reason = reason.as_str(),
                    "plugin declares an autumn-web requirement that cannot be evaluated; \
                     compatibility was NOT checked (run `autumn plugin-check` on the plugin)"
                );
            }
        }
    }

    /// Declare a plugin-owned top-level config section so it coexists with
    /// `server.strict_config = true`.
    ///
    /// Core's [`AutumnConfig`](crate::config::AutumnConfig) schema is closed: any
    /// top-level `[root]` table it does not know about is an unknown key. Under
    /// `strict_config`, an unknown root is a **hard** boot error. A plugin that
    /// reads its own top-level table — for example `autumn-media-plugin` reading
    /// `[media]` via raw TOML — would therefore make a `strict_config` app fail
    /// at boot with `unknown key "media"`.
    ///
    /// Calling `config_section("media")` registers `[media]` as a **known,
    /// opaque** section: the strict unknown-key check accepts the root and does
    /// **not** validate its contents (the plugin owns that — core has no schema
    /// for it). The seam is **fail-closed**: only the roots a plugin explicitly
    /// declares are exempt; every other unknown top-level root still hard-fails,
    /// so a typo like `[medai]` is still caught.
    ///
    /// Call this from your [`Plugin::build`](crate::plugin::Plugin::build)
    /// implementation, where the plugin is applied to the builder:
    ///
    /// ```ignore
    /// impl Plugin for MediaPlugin {
    ///     fn build(self, app: AppBuilder) -> AppBuilder {
    ///         app.config_section("media") // `[media]` is now strict-config-safe
    ///         // … register routes, jobs, startup hooks, …
    ///     }
    /// }
    /// ```
    ///
    /// The declared roots are threaded into the default config loader
    /// ([`TomlEnvConfigLoader`](crate::config::TomlEnvConfigLoader)); a fully
    /// custom loader installed via
    /// [`with_config_loader`](AppBuilder::with_config_loader) owns its own
    /// strict-config handling and is unaffected.
    ///
    /// Future: an optional eager per-section validation hook (handing each
    /// plugin its raw `[root]` table at boot to validate uniformly) could be
    /// layered on top of this registry later. It is deliberately deferred — the
    /// media plugin already fail-fast-validates its own `[media]` config in its
    /// startup hook, and an eager hook adds callback-storage and error-surface
    /// plumbing this declarative seam does not need.
    #[must_use]
    pub fn config_section(mut self, root: impl Into<String>) -> Self {
        self.plugin_config_roots.insert(root.into());
        self
    }

    /// Return `true` if the given top-level config root has been declared as a
    /// plugin config section via [`config_section`](AppBuilder::config_section).
    ///
    /// Mirrors [`has_plugin`](AppBuilder::has_plugin); useful for tests and
    /// builder introspection.
    #[must_use]
    pub fn has_config_section(&self, root: &str) -> bool {
        self.plugin_config_roots.contains(root)
    }

    /// Register a named [`MetricsSource`](crate::actuator::MetricsSource) that contributes
    /// metric families to `/actuator/prometheus` and `/actuator/metrics`.
    ///
    /// The `name` is a stable identifier used for:
    /// - Duplicate-registration detection (same behaviour as duplicate plugins: a
    ///   `tracing::warn!` is emitted and the second registration is skipped).
    /// - The `source` label in the `autumn_metrics_source_errors_total` counter
    ///   that increments when a source panics during a scrape.
    ///
    /// `Plugin::build` implementations can call this to wire a source with no
    /// extra application-level glue code.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::actuator::{MetricsSource, MetricFamily, MetricKind, MetricSample};
    /// use autumn_web::app::AppBuilder;
    /// use std::sync::Arc;
    ///
    /// struct QueueMetrics;
    ///
    /// impl MetricsSource for QueueMetrics {
    ///     fn collect(&self) -> Vec<MetricFamily> {
    ///         vec![MetricFamily {
    ///             name: "myapp_queue_depth".to_string(),
    ///             help: "Current queue depth".to_string(),
    ///             kind: MetricKind::Gauge,
    ///             samples: vec![MetricSample { labels: vec![], value: 42.0 }],
    ///         }]
    ///     }
    /// }
    ///
    /// autumn_web::app()
    ///     .metrics_source("myapp_queue", Arc::new(QueueMetrics));
    /// ```
    #[must_use]
    pub fn metrics_source(
        mut self,
        name: impl Into<String>,
        source: Arc<dyn crate::actuator::MetricsSource>,
    ) -> Self {
        let name = name.into();
        if self.metrics_sources.iter().any(|(n, _)| n == &name) {
            tracing::warn!(
                source_name = %name,
                "MetricsSource '{}' is already registered; skipping duplicate",
                name
            );
            return self;
        }
        self.metrics_sources.push((name, source));
        self
    }

    /// Register a custom [`HealthIndicator`](crate::actuator::HealthIndicator) with the application.
    ///
    /// The indicator's [`check`](crate::actuator::HealthIndicator::check) method is called on every
    /// `/actuator/health` request (and on `/ready` for `Readiness`-group indicators).
    ///
    /// Duplicate registration names are silently ignored (a warning is logged).
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    /// use autumn_web::actuator::{HealthCheckOutput, HealthIndicator};
    ///
    /// struct StripeIndicator;
    /// impl HealthIndicator for StripeIndicator {
    ///     fn check(&self) -> futures::future::BoxFuture<'_, HealthCheckOutput> {
    ///         Box::pin(async move { HealthCheckOutput::up() })
    ///     }
    /// }
    ///
    /// autumn_web::app()
    ///     .health_indicator("stripe", Arc::new(StripeIndicator));
    /// ```
    #[must_use]
    pub fn health_indicator(
        mut self,
        name: impl Into<String>,
        indicator: Arc<dyn crate::actuator::HealthIndicator>,
    ) -> Self {
        let name = name.into();
        // Reserved for the built-in primary, shard and fleet indicators. A custom
        // "db" indicator would gate the aggregate status while the built-in ping
        // owns the `components.db` display.
        #[cfg(feature = "db")]
        if name == "db" || name == "db:fleet" || name.starts_with("db:shard:") {
            tracing::warn!(
                indicator_name = %name,
                "\"db\", \"db:fleet\" and \"db:shard:*\" are reserved built-in health indicator \
                 names; registration skipped. Use a different name for your custom indicator."
            );
            return self;
        }
        if self.health_indicators.iter().any(|(n, _, _)| n == &name) {
            tracing::warn!(
                indicator_name = %name,
                "HealthIndicator '{}' is already registered; skipping duplicate",
                name
            );
            return self;
        }
        let group = indicator.group();
        self.health_indicators.push((name, group, indicator));
        self
    }

    /// Register embedded Diesel migrations with the application.
    ///
    /// When migrations are registered:
    /// - They always target the primary/write database role
    ///   (`database.primary_url`, falling back to legacy `database.url`).
    /// - In **dev** mode, pending migrations run automatically on startup.
    /// - In **prod** mode, pending migrations are logged as warnings but
    ///   not applied -- use a one-shot `autumn migrate` job before rolling web
    ///   replicas.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use autumn_web::migrate::{EmbeddedMigrations, embed_migrations};
    ///
    /// const MIGRATIONS: EmbeddedMigrations = embed_migrations!();
    ///
    /// #[autumn_web::main]
    /// async fn main() {
    ///     autumn_web::app()
    ///         .routes(routes![...])
    ///         .migrations(MIGRATIONS)
    ///         .run()
    ///         .await;
    /// }
    /// ```
    ///
    #[cfg(feature = "db")]
    #[must_use]
    pub fn migrations(mut self, migrations: migrate::EmbeddedMigrations) -> Self {
        self.migrations
            .push(("app", migrations, migrate::MigrationScope::Everywhere, None));
        self
    }

    /// Register embedded migrations for some of the databases only.
    ///
    /// [`Self::migrations`] sends a set to the control database and to every
    /// shard (`[[database.shards]]`, or each `[database.fleet]` file). Use
    /// this method to keep a set on one side:
    ///
    /// - [`MigrationScope::Control`](migrate::MigrationScope::Control): the
    ///   control database only. For control-plane tables, such as a table
    ///   that records the state of each tenant.
    /// - [`MigrationScope::Shards`](migrate::MigrationScope::Shards): every
    ///   shard only. For tenant data.
    ///
    /// The set runs at the same points as [`Self::migrations`], with the
    /// same auto-apply policy. With no shard and no fleet, the one database
    /// gets every scope.
    ///
    /// `autumn migrate` and `autumn fleet migrate` read the scope from the
    /// directory name ([`MigrationScope::directory`](migrate::MigrationScope::directory)).
    /// Embed `migrations-control/` as `Control` and `migrations-shards/` as
    /// `Shards`, so the CLI and boot apply the same sets.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use autumn_web::migrate::{EmbeddedMigrations, MigrationScope, embed_migrations};
    ///
    /// const CONTROL: EmbeddedMigrations = embed_migrations!("migrations-control");
    /// const TENANT: EmbeddedMigrations = embed_migrations!("migrations-shards");
    ///
    /// autumn_web::app()
    ///     .migrations_for(MigrationScope::Control, CONTROL)
    ///     .migrations_for(MigrationScope::Shards, TENANT)
    ///     .run()
    ///     .await;
    /// ```
    #[cfg(feature = "db")]
    #[must_use]
    pub fn migrations_for(
        mut self,
        scope: migrate::MigrationScope,
        migrations: migrate::EmbeddedMigrations,
    ) -> Self {
        self.migrations.push(("app", migrations, scope, None));
        self
    }

    /// Register embedded Diesel migrations owned by a plugin or other
    /// third-party integration, distinct from the app's own
    /// [`Self::migrations`].
    ///
    /// Functionally identical to [`Self::migrations`] — the set is applied at
    /// the same startup / one-shot points, subject to the same dev/prod
    /// auto-apply policy — but tagged with `name` (e.g.
    /// `"autumn-admin-plugin"`) rather than the generic `"app"` label
    /// [`Self::migrations`] uses.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// autumn_web::app()
    ///     .plugin_migrations("autumn-admin-plugin", autumn_admin_plugin::MIGRATIONS)
    ///     .migrations(MIGRATIONS)
    ///     .run()
    ///     .await;
    /// ```
    ///
    /// # Version collisions are resolved automatically, never rejected
    ///
    /// Diesel's `__diesel_schema_migrations` table is keyed by **version
    /// alone** — it has no notion of which registered source (the
    /// framework, a plugin, the app's own `migrations/`) recorded a
    /// version. Nothing coordinates timestamps across a plugin, the
    /// framework, and an app, so it is entirely normal for two
    /// independently authored migrations to reuse the same version by
    /// coincidence — e.g. both picking an all-zero placeholder for their
    /// first migration. Applied naively, whichever set's apply runs first
    /// would "win" the version, and every other set's same-versioned
    /// migration would be skipped forever as "already applied" even though
    /// its `up.sql` never actually ran.
    ///
    /// Rather than reject this — which would leave an app unable to use a
    /// plugin at all until someone renames a migration in a dependency they
    /// may not control — the framework detects the collision at apply time
    /// (across every registered set, including ones the framework itself
    /// folds in) and transparently tracks one of the colliding migrations
    /// under a distinguishing substitute version, so **both** migrations
    /// still apply. This is logged at `INFO` so it is visible, not silent.
    /// A version reused under the exact same full migration name (e.g. a
    /// shard-required set folded verbatim into another bundle too) is the
    /// separate, intentional, harmless case and is left untouched.
    ///
    /// Which of two colliding migrations keeps the plain version is decided
    /// by a fixed rule — the lexicographically-first full migration name —
    /// derived purely from the migrations' own content, **not** from
    /// registration order. So reordering `.migrations()`/`.plugin_migrations()`
    /// calls, or adding a new plugin, never changes an already-settled
    /// assignment for a collision that existed before.
    ///
    /// One case this cannot make safe on its own: introducing a **new**
    /// colliding source against a database that has **already** applied one
    /// side of the collision under its plain version from an *earlier*
    /// deploy (before the new source ever existed). Diesel's tracking table
    /// records only the bare version string, not which migration produced
    /// it, so there is no way to recover that history after the fact — the
    /// fixed rule above has no way to know a version it would assign to the
    /// new source is actually already claimed, in the real database, by the
    /// older one. If you introduce a plugin whose migrations might collide
    /// with an already-deployed app, verify manually before rolling out
    /// (e.g. confirm the plugin's expected tables don't already exist under
    /// a different name) rather than relying on this to resolve it for you.
    ///
    /// A second, narrower residual gap: `autumn migrate status` / `autumn
    /// migrate down` (the CLI's user-migration status and rollback commands)
    /// and the migration checksum/drift-detection system (`autumn migrate
    /// record-checksums`'s baseline and its later validation) all resolve
    /// applied versions against the app's own `migrations/` directory only —
    /// none of them have visibility into which plugins were registered at
    /// runtime. If your own app's migration is the one that loses a
    /// collision and gets tracked under a substitute version: `migrate
    /// status`/`migrate down` cannot currently resolve or revert it by name
    /// (reverting it needs manual intervention — inspect
    /// `__diesel_schema_migrations` directly); and checksum baselining/drift
    /// detection cannot see it either, so a later edit to that migration's
    /// `up.sql` will not trigger the drift guard. A plugin's own migrations
    /// are unaffected by either gap, since neither system touches plugin
    /// migrations either way. Fixing this needs the full registered
    /// migration set (not just the app's own directory) threaded through to
    /// these CLI-facing functions — out of scope for the auto-resolution
    /// added here.
    ///
    /// A third, even narrower edge case: an already-applied migration's
    /// substitute version is recomputed fresh on every startup from the
    /// CURRENTLY registered sources, reserved only against versions those
    /// sources currently claim. If a later release adds an entirely new
    /// migration whose own raw version happens to exactly equal an
    /// already-applied substitute (astronomically unlikely in practice,
    /// since a substitute is a source-name hash suffix no ordinary migration
    /// timestamp would organically collide with), the already-applied
    /// migration's substitute would be reassigned to free up that version —
    /// changing a previously-settled collision's tracked identity. This is
    /// accepted as a residual risk rather than solved by, say, persisting
    /// substitute assignments to the database, which the framework does not
    /// otherwise need to do.
    #[cfg(feature = "db")]
    #[must_use]
    pub fn plugin_migrations(
        mut self,
        name: &'static str,
        migrations: migrate::EmbeddedMigrations,
    ) -> Self {
        self.migrations
            .push((name, migrations, migrate::MigrationScope::Everywhere, None));
        self
    }

    /// Register the app's embedded migrations into one Postgres schema.
    ///
    /// Each migration runs with `schema` first on the `search_path`. The
    /// schema is made when it does not exist. So an unqualified
    /// `CREATE TABLE campaigns` makes `marketing.campaigns`. A qualified name
    /// stays as written. The set runs at the same points as
    /// [`Self::migrations`].
    ///
    /// Postgres only. A `SQLite` database refuses the set at boot.
    /// `autumn migrate` does not see an embedded set; run it with
    /// `AUTUMN_MIGRATE=1`, or write `marketing.campaigns` in a `migrations/`
    /// file.
    ///
    /// ```rust,ignore
    /// const MARKETING: EmbeddedMigrations = embed_migrations!("migrations-marketing");
    ///
    /// autumn_web::app()
    ///     .migrations_in_schema("marketing", MARKETING)
    ///     .run()
    ///     .await;
    /// ```
    #[cfg(feature = "db")]
    #[must_use]
    pub fn migrations_in_schema(
        mut self,
        schema: &'static str,
        migrations: migrate::EmbeddedMigrations,
    ) -> Self {
        self.migrations.push((
            "app",
            migrations,
            migrate::MigrationScope::Everywhere,
            Some(schema),
        ));
        self
    }

    /// Register a plugin's embedded migrations into one Postgres schema.
    ///
    /// The same as [`Self::plugin_migrations`], with the schema rule of
    /// [`Self::migrations_in_schema`]. Use it to put a plugin's tables into
    /// the schema of the boundary that owns them.
    ///
    /// ```rust,ignore
    /// autumn_web::app()
    ///     .plugin_migrations_in_schema("autumn-admin-plugin", "admin", autumn_admin_plugin::MIGRATIONS)
    ///     .run()
    ///     .await;
    /// ```
    #[cfg(feature = "db")]
    #[must_use]
    pub fn plugin_migrations_in_schema(
        mut self,
        name: &'static str,
        schema: &'static str,
        migrations: migrate::EmbeddedMigrations,
    ) -> Self {
        self.migrations.push((
            name,
            migrations,
            migrate::MigrationScope::Everywhere,
            Some(schema),
        ));
        self
    }

    /// [`Self::plugin_migrations`] for some of the databases only. The
    /// scopes are those of [`Self::migrations_for`]. A plugin can register a
    /// `Control` or `Shards` set and not check the topology: with no shard
    /// and no fleet, the one database gets every scope.
    ///
    /// The version-collision rules of [`Self::plugin_migrations`] apply to
    /// each database separately. On one database, a `Control` set and a
    /// `Shards` set share a collision map. When you add a fleet or a shard
    /// later, the map of that database changes. Do not give two scopes the
    /// same migration version.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use autumn_web::migrate::MigrationScope;
    ///
    /// autumn_web::app()
    ///     .plugin_migrations_for("my-plugin", MigrationScope::Control, my_plugin::CONTROL)
    ///     .plugin_migrations_for("my-plugin", MigrationScope::Shards, my_plugin::TENANT)
    ///     .run()
    ///     .await;
    /// ```
    #[cfg(feature = "db")]
    #[must_use]
    pub fn plugin_migrations_for(
        mut self,
        name: &'static str,
        scope: migrate::MigrationScope,
        migrations: migrate::EmbeddedMigrations,
    ) -> Self {
        self.migrations.push((name, migrations, scope, None));
        self
    }

    /// Embed the app's `static/` tree into the binary for single-binary deploys.
    ///
    /// Pass the directory produced by [`embed_static!`](crate::embed_static)
    /// (requires the `embed-assets` feature). When set, `/static/*` is served
    /// from the binary and `asset_url()` resolves against the embedded
    /// fingerprint manifest — copying only the release binary into an empty
    /// directory serves every referenced asset with no `static/` sidecar.
    /// Because the manifest and the files are baked from the same build,
    /// fingerprint-vs-manifest drift is impossible.
    ///
    /// This is a release-time concern: leave it unset in development so CSS/JS
    /// hot-reload keeps serving from disk.
    ///
    /// ```rust,ignore
    /// static STATIC: autumn_web::include_dir::Dir = autumn_web::embed_static!();
    ///
    /// #[autumn_web::main]
    /// async fn main() {
    ///     autumn_web::app().embedded_static(&STATIC).run().await;
    /// }
    /// ```
    #[cfg(feature = "embed-assets")]
    #[must_use]
    pub const fn embedded_static(mut self, dir: &'static include_dir::Dir<'static>) -> Self {
        self.embedded_static = Some(crate::assets::EmbeddedStaticDir(dir));
        self
    }

    /// Embed the app's i18n locale bundles into the binary.
    ///
    /// Pass the directory produced by [`embed_locales!`](crate::embed_locales)
    /// (requires the `embed-assets` and `i18n` features). When set (and no
    /// explicit [`i18n`](AppBuilder::i18n) bundle was provided), all configured
    /// locales render from the binary with no `i18n/` sidecar directory.
    ///
    /// ```rust,ignore
    /// static LOCALES: autumn_web::include_dir::Dir = autumn_web::embed_locales!();
    ///
    /// #[autumn_web::main]
    /// async fn main() {
    ///     autumn_web::app().embedded_locales(&LOCALES).run().await;
    /// }
    /// ```
    #[cfg(all(feature = "embed-assets", feature = "i18n"))]
    #[must_use]
    pub const fn embedded_locales(mut self, dir: &'static include_dir::Dir<'static>) -> Self {
        self.embedded_locales = Some(dir);
        self
    }
}
