//! Framework configuration with sensible defaults and profile-based layering.
//!
//! Autumn uses a five-layer configuration system where each layer
//! overrides the previous one:
//!
//! 1. **Framework defaults** (this module) -- compiled into the binary.
//! 2. **Profile smart defaults** -- per-profile values for `dev`/`prod`.
//! 3. **`autumn.toml`** -- project-level overrides checked into source control.
//! 4. **`[profile.{name}]` in `autumn.toml`** -- profile-specific overrides.
//! 5. **`autumn-{profile}.toml`** -- legacy profile-specific overrides.
//! 6. **`AUTUMN_*` environment variables** -- deployment/CI overrides.
//!
//! An Autumn application runs with zero configuration -- every field
//! has a sensible default value. Override only what you need.
//!
//! # Local-dev `.env` files
//!
//! A project-root `.env` file is a **local-dev feeder for the highest layer**
//! (the `AUTUMN_*` env-var layer) -- it does *not* add a new precedence tier.
//! Values parsed from `.env` populate env-layer keys that are still unset; a
//! real environment variable of the same name always wins. Auto-loaded in the
//! `dev` and `test` profiles and ignored in `prod` unless `AUTUMN_DOTENV=1`.
//! Files load in order `.env` -> `.env.local` -> `.env.{profile}` ->
//! `.env.{profile}.local`, and earlier files (and real env vars) win. See the
//! [`dotenv`](crate::dotenv) module.
//!
//! # Profiles
//!
//! Profiles are resolved in precedence order:
//! 1. `AUTUMN_ENV` environment variable
//! 2. `AUTUMN_PROFILE` environment variable (legacy alias)
//! 3. `--profile` CLI flag
//! 4. Auto-detect from debug/release build mode
//!
//! # Example
//!
//! ```rust
//! use autumn_web::config::AutumnConfig;
//!
//! // All defaults -- no file needed
//! let config = AutumnConfig::default();
//! assert_eq!(config.server.port, 3000);
//! assert_eq!(config.server.host, "127.0.0.1");
//! assert!(config.database.url.is_none());
//! ```
//!
//! # Environment variable reference
//!
//! | Variable | Config field | Type |
//! |----------|-------------|------|
//! | `AUTUMN_SERVER__PORT` | `server.port` | `u16` |
//! | `AUTUMN_SERVER__HOST` | `server.host` | `String` |
//! | `AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS` | `server.shutdown_timeout_secs` | `u64` |
//! | `AUTUMN_SERVER__PRESTOP_GRACE_SECS` | `server.prestop_grace_secs` | `u64` |
//! | `AUTUMN_SERVER__UPGRADE__ENABLED` | `server.upgrade.enabled` | `bool` |
//! | `AUTUMN_SERVER__UPGRADE__READY_TIMEOUT_SECS` | `server.upgrade.ready_timeout_secs` | `u64` |
//! | `AUTUMN_SERVER__TIMEOUTS__REQUEST_TIMEOUT_MS` | `server.timeouts.request_timeout_ms` | `u64` |
//! | `AUTUMN_SERVER__TIMEOUTS__ACCEPT_DEADLINE_HEADER` | `server.timeouts.accept_deadline_header` | `bool` |
//! | `AUTUMN_SERVER__HTTP__HEADER_READ_TIMEOUT_MS` | `server.http.header_read_timeout_ms` | `u64` |
//! | `AUTUMN_SERVER__HTTP__KEEP_ALIVE_TIMEOUT_MS` | `server.http.keep_alive_timeout_ms` | `u64` |
//! | `AUTUMN_SERVER__HTTP__MAX_HEADER_BYTES` | `server.http.max_header_bytes` | `usize` |
//! | `AUTUMN_SERVER__HTTP__HTTP2_MAX_CONCURRENT_STREAMS` | `server.http.http2_max_concurrent_streams` | `u32` |
//! | `AUTUMN_SERVER__HTTP__MAX_CONNECTIONS` | `server.http.max_connections` | `usize` |
//! | `AUTUMN_SERVER__HTTP3__ENABLED` | `server.http3.enabled` | `bool` |
//! | `AUTUMN_SERVER__HTTP3__PORT` | `server.http3.port` | `u16` |
//! | `AUTUMN_SERVER__HTTP3__MAX_IDLE_TIMEOUT_SECS` | `server.http3.max_idle_timeout_secs` | `u64` |
//! | `AUTUMN_SERVER__HTTP3__MAX_CONCURRENT_BIDI_STREAMS` | `server.http3.max_concurrent_bidi_streams` | `u32` |
//! | `AUTUMN_SERVER__HTTP3__ALT_SVC_MAX_AGE` | `server.http3.alt_svc_max_age` | `u64` |
//! | `AUTUMN_REALTIME__MAX_CONNECTIONS` | `realtime.max_connections` | `usize` |
//! | `AUTUMN_REALTIME__MAX_MESSAGE_BYTES` | `realtime.max_message_bytes` | `usize` |
//! | `AUTUMN_REALTIME__PING_INTERVAL_MS` | `realtime.ping_interval_ms` | `u64` |
//! | `AUTUMN_REALTIME__IDLE_TIMEOUT_MS` | `realtime.idle_timeout_ms` | `u64` |
//! | `AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS` | `server.max_concurrent_requests` | `usize` |
//! | `AUTUMN_SERVER__CAPACITY_CONTRACT` | `server.capacity_contract` | `String` |
//! | `AUTUMN_SERVER__STRICT_CONFIG` | `server.strict_config` | `bool` |
//! | `AUTUMN_DATABASE__URL` | `database.url` | `String` |
//! | `AUTUMN_DATABASE__PRIMARY_URL` | `database.primary_url` | `String` |
//! | `AUTUMN_DATABASE__REPLICA_URL` | `database.replica_url` | `String` |
//! | `AUTUMN_DATABASE__POOL_SIZE` | `database.pool_size` | `usize` |
//! | `AUTUMN_DATABASE__PRIMARY_POOL_SIZE` | `database.primary_pool_size` | `usize` |
//! | `AUTUMN_DATABASE__REPLICA_POOL_SIZE` | `database.replica_pool_size` | `usize` |
//! | `AUTUMN_DATABASE__REPLICA_FALLBACK` | `database.replica_fallback` | `fail_readiness` / `primary` |
//! | `AUTUMN_DATABASE__REPLICA_MAX_LAG_MS` | `database.replica_max_lag_ms` | `u64` |
//! | `AUTUMN_DATABASE__WARN_ON_POOLER` | `database.warn_on_pooler` | `bool` |
//! | `AUTUMN_DATABASE__CONNECT_TIMEOUT_SECS` | `database.connect_timeout_secs` | `u64` |
//! | `AUTUMN_DATABASE__STARTUP_WAIT_SECS` | `database.startup_wait_secs` | `u64` |
//! | `AUTUMN_DATABASE__AUTO_MIGRATE` | `database.auto_migrate` | `Option<bool>` |
//! | `AUTUMN_DATABASE__AUTO_MIGRATE_IN_PRODUCTION` | `database.auto_migrate_in_production` | `bool` |
//! | `AUTUMN_DATABASE__STATEMENT_TIMEOUT` | `database.statement_timeout` | duration (`"30s"`, ms); empty clears |
//! | `AUTUMN_DATABASE__IDLE_IN_TRANSACTION_TIMEOUT` | `database.idle_in_transaction_timeout` | duration; empty clears |
//! | `AUTUMN_DATABASE__MIGRATION_LOCK_TIMEOUT` | `database.migration_lock_timeout` | duration; empty is ignored |
//! | `AUTUMN_DATABASE__MIGRATION_LOCK_RETRIES` | `database.migration_lock_retries` | `u32` |
//! | `AUTUMN_DATABASE__MMAP_SIZE` | `database.mmap_size` | `u64` (bytes; `0` = off) |
//! | `AUTUMN_DATABASE__CACHE_SIZE_KIB` | `database.cache_size_kib` | `u64` (KiB; `0` = `SQLite` default) |
//! | `AUTUMN_DATABASE__FLEET__MODE` | `database.fleet.mode` | `tenant` / `slot` |
//! | `AUTUMN_DATABASE__FLEET__ROOT` | `database.fleet.root` | `String` |
//! | `AUTUMN_DATABASE__FLEET__PATH` | `database.fleet.path` | `String` |
//! | `AUTUMN_DATABASE__FLEET__MAX_OPEN` | `database.fleet.max_open` | `usize` |
//! | `AUTUMN_DATABASE__FLEET__MAX_OPEN_POLICY` | `database.fleet.max_open_policy` | `soft` / `wait` / `refuse` |
//! | `AUTUMN_DATABASE__FLEET__MAX_RESIDENT_BYTES` | `database.fleet.max_resident_bytes` | `u64` |
//! | `AUTUMN_DATABASE__FLEET__MIN_RESIDENCY` | `database.fleet.min_residency` | duration; empty is `2s` |
//! | `AUTUMN_DATABASE__FLEET__POOL_SIZE` | `database.fleet.pool_size` | `usize` |
//! | `AUTUMN_DATABASE__FLEET__CREATE_ON_DEMAND` | `database.fleet.create_on_demand` | `Option<bool>` |
//! | `AUTUMN_DATABASE__FLEET__IDLE_CLOSE_SECS` | `database.fleet.idle_close_secs` | `u64` |
//! | `AUTUMN_DATABASE__FLEET__RESTORE_MISSING` | `database.fleet.restore_missing` | `bool` |
//! | `AUTUMN_DATABASE__FLEET__REPLICA_RETENTION_AFTER_DELETE` | `database.fleet.replica_retention_after_delete` | duration; empty is `0` |
//! | `AUTUMN_DATABASE__FLEET__RESTORE_CHECK_SAMPLE` | `database.fleet.restore_check_sample` | `usize` |
//! | `AUTUMN_DATABASE__FLEET__REPLICATION_WORKERS` | `database.fleet.replication_workers` | `usize` |
//! | `AUTUMN_DATABASE__FLEET__REPLICA_KEY` | `database.fleet.replica_key` | `String`; empty is the default |
//! | `AUTUMN_DATABASE__FLEET__MMAP_SIZE` | `database.fleet.mmap_size` | `u64` (bytes; `0` = off) |
//! | `AUTUMN_DATABASE__FLEET__CACHE_SIZE_KIB` | `database.fleet.cache_size_kib` | `u64` (KiB; `0` = `SQLite` default) |
//! | `AUTUMN_DATABASE__FLEET__OWNERSHIP__OWNER` | `database.fleet.ownership.owner` | `String` (creates the section) |
//! | `AUTUMN_DATABASE__FLEET__OWNERSHIP__SLOTS` | `database.fleet.ownership.slots` | comma-separated `N` / `A-B` |
//! | `AUTUMN_DATABASE__FLEET__OWNERSHIP__LEASE_SECS` | `database.fleet.ownership.lease_secs` | `u64` |
//! | `AUTUMN_DATABASE__SHARDS__{i}__NAME` | `database.shards[i].name` | `String` |
//! | `AUTUMN_DATABASE__SHARDS__{i}__PRIMARY_URL` | `database.shards[i].primary_url` | `String` |
//! | `AUTUMN_DATABASE__SHARDS__{i}__SLOTS` | `database.shards[i].slots` | CSV of indices / `A-B` ranges |
//! | `AUTUMN_DATABASE__SHARDS__{i}__REPLICA_URL` | `database.shards[i].replica_url` | `String` |
//! | `AUTUMN_DATABASE__SHARDS__{i}__PRIMARY_POOL_SIZE` | `database.shards[i].primary_pool_size` | `usize` |
//! | `AUTUMN_DATABASE__SHARDS__{i}__REPLICA_POOL_SIZE` | `database.shards[i].replica_pool_size` | `usize` |
//! | `AUTUMN_DATABASE__SHARDS__{i}__REPLICA_FALLBACK` | `database.shards[i].replica_fallback` | `fail_readiness` / `primary` |
//! | `AUTUMN_DATABASE__ROLES` | `database.roles` | comma-separated boundary names; each has `__<NAME>__URL`, `__USER`, `__PASSWORD`, `__POOL_SIZE` |
//! | `AUTUMN_LOG__LEVEL` | `log.level` | tracing filter directive |
//! | `AUTUMN_LOG__FORMAT` | `log.format` | `Auto` / `Pretty` / `Json` |
//! | `AUTUMN_TELEMETRY__ENABLED` | `telemetry.enabled` | `bool` |
//! | `AUTUMN_TELEMETRY__SERVICE_NAME` | `telemetry.service_name` | `String` |
//! | `AUTUMN_TELEMETRY__SERVICE_NAMESPACE` | `telemetry.service_namespace` | `String` |
//! | `AUTUMN_TELEMETRY__SERVICE_VERSION` | `telemetry.service_version` | `String` |
//! | `AUTUMN_TELEMETRY__ENVIRONMENT` | `telemetry.environment` | `String` |
//! | `AUTUMN_TELEMETRY__OTLP_ENDPOINT` | `telemetry.otlp_endpoint` | `String` |
//! | `AUTUMN_TELEMETRY__PROTOCOL` | `telemetry.protocol` | `Grpc` / `HttpProtobuf` |
//! | `AUTUMN_TELEMETRY__STRICT` | `telemetry.strict` | `bool` |
//! | `AUTUMN_TELEMETRY__SAMPLE_RATIO` | `telemetry.sample_ratio` | `f64` |
//! | `AUTUMN_METRICS__MAX_SERIES_PER_METRIC` | `metrics.max_series_per_metric` | `usize` |
//! | `AUTUMN_METRICS__MAX_INSTRUMENTS` | `metrics.max_instruments` | `usize` |
//! | `AUTUMN_METRICS__MAX_LABELS_PER_SERIES` | `metrics.max_labels_per_series` | `usize` |
//! | `AUTUMN_HEALTH__PATH` | `health.path` | `String` |
//! | `AUTUMN_HEALTH__LIVE_PATH` | `health.live_path` | `String` |
//! | `AUTUMN_HEALTH__READY_PATH` | `health.ready_path` | `String` |
//! | `AUTUMN_HEALTH__STARTUP_PATH` | `health.startup_path` | `String` |
//! | `AUTUMN_HEALTH__DETAILED` | `health.detailed` | `bool` |
//! | `AUTUMN_HEALTH__ENABLED` | `health.enabled` | `bool` |
//! | `AUTUMN_HEALTH__CACHE_TTL_MS` | `health.cache_ttl_ms` | `u64` |
//! | `AUTUMN_HEALTH__PING_TIMEOUT_MS` | `health.ping_timeout_ms` | `u64` |
//! | `AUTUMN_HEALTH__REDIS_READINESS` | `health.redis_readiness` | `bool` |
//! | `AUTUMN_HEALTH__DB_READINESS` | `health.db_readiness` | `bool` |
//! | `AUTUMN_CORS__ALLOWED_ORIGINS` | `cors.allowed_origins` | comma-separated `String` |
//! | `AUTUMN_CORS__ALLOWED_METHODS` | `cors.allowed_methods` | comma-separated `String` |
//! | `AUTUMN_CORS__ALLOWED_HEADERS` | `cors.allowed_headers` | comma-separated `String` |
//! | `AUTUMN_CORS__ALLOW_CREDENTIALS` | `cors.allow_credentials` | `bool` |
//! | `AUTUMN_CORS__MAX_AGE_SECS` | `cors.max_age_secs` | `u64` |
//! | `AUTUMN_CACHE__BACKEND` | `cache.backend` | `memory` / `redis` |
//! | `AUTUMN_CACHE__REDIS__URL` | `cache.redis.url` | `String` |
//! | `AUTUMN_CACHE__REDIS__KEY_PREFIX` | `cache.redis.key_prefix` | `String` |
//! | `AUTUMN_SESSION__BACKEND` | `session.backend` | `memory` / `redis` |
//! | `AUTUMN_SESSION__COOKIE_NAME` | `session.cookie_name` | `String` |
//! | `AUTUMN_SESSION__MAX_AGE_SECS` | `session.max_age_secs` | `u64` |
//! | `AUTUMN_SESSION__SECURE` | `session.secure` | `bool` |
//! | `AUTUMN_SESSION__SAME_SITE` | `session.same_site` | `String` |
//! | `AUTUMN_SESSION__HTTP_ONLY` | `session.http_only` | `bool` |
//! | `AUTUMN_SESSION__PATH` | `session.path` | `String` |
//! | `AUTUMN_SESSION__ALLOW_MEMORY_IN_PRODUCTION` | `session.allow_memory_in_production` | `bool` |
//! | `AUTUMN_SESSION__REDIS__URL` | `session.redis.url` | `String` |
//! | `AUTUMN_SESSION__REDIS__KEY_PREFIX` | `session.redis.key_prefix` | `String` |
//! | `AUTUMN_CHANNELS__BACKEND` | `channels.backend` | `in_process` / `redis` |
//! | `AUTUMN_CHANNELS__CAPACITY` | `channels.capacity` | `usize` |
//! | `AUTUMN_CHANNELS__REPLAY_BUFFER` | `channels.replay_buffer` | `usize` |
//! | `AUTUMN_CHANNELS__REDIS__URL` | `channels.redis.url` | `String` |
//! | `AUTUMN_CHANNELS__REDIS__KEY_PREFIX` | `channels.redis.key_prefix` | `String` |
//! | `AUTUMN_JOBS__BACKEND` | `jobs.backend` | `local` / `postgres` / `redis` / `sqlite` |
//! | `AUTUMN_JOBS__SQLITE__VISIBILITY_TIMEOUT_MS` | `jobs.sqlite.visibility_timeout_ms` | `u64` |
//! | `AUTUMN_JOBS__SQLITE__POLL_INTERVAL_MS` | `jobs.sqlite.poll_interval_ms` | `u64` |
//! | `AUTUMN_JOBS__WORKERS` | `jobs.workers` | `usize` |
//! | `AUTUMN_JOBS__PIN` | `jobs.pin` | comma-separated queue names |
//! | `AUTUMN_JOBS__MAX_ATTEMPTS` | `jobs.max_attempts` | `u32` |
//! | `AUTUMN_JOBS__INITIAL_BACKOFF_MS` | `jobs.initial_backoff_ms` | `u64` |
//! | `AUTUMN_JOBS__MAX_BACKOFF_MS` | `jobs.max_backoff_ms` | `u64` |
//! | `AUTUMN_JOBS__DEFAULT_TIMEOUT_MS` | `jobs.default_timeout_ms` | `u64` |
//! | `AUTUMN_JOBS__REDIS__URL` | `jobs.redis.url` | `String` |
//! | `AUTUMN_JOBS__REDIS__KEY_PREFIX` | `jobs.redis.key_prefix` | `String` |
//! | `AUTUMN_JOBS__REDIS__VISIBILITY_TIMEOUT_MS` | `jobs.redis.visibility_timeout_ms` | `u64` |
//! | `AUTUMN_JOBS__REDIS__DEAD_LETTER_LIMIT` | `jobs.redis.dead_letter_limit` | `usize` (`0` = unbounded) |
//! | `AUTUMN_JOBS__POSTGRES__VISIBILITY_TIMEOUT_MS` | `jobs.postgres.visibility_timeout_ms` | `u64` |
//! | `AUTUMN_JOBS__POSTGRES__SHARD_LOCAL` | `jobs.postgres.shard_local` | `bool` |
//! | `AUTUMN_JOBS__TENANTS__MAX_CONCURRENT` | `jobs.tenants.max_concurrent` | `usize` (`0` = no limit) |
//! | `AUTUMN_JOBS__TENANTS__LANES` | `jobs.tenants.lanes` | `u16` (`0` = off) |
//! | `AUTUMN_JOBS__TENANTS__LANES_PER_TENANT` | `jobs.tenants.lanes_per_tenant` | `u16` |
//! | `AUTUMN_JOBS__TRACKING__TTL_SECS` | `jobs.tracking.ttl_secs` | `u64` |
//! | `AUTUMN_JOBS__TRACKING__ROUTE_ENABLED` | `jobs.tracking.route_enabled` | `bool` |
//! | `AUTUMN_OUTBOX__ENABLED` | `outbox.enabled` | `bool` |
//! | `AUTUMN_OUTBOX__POLL_INTERVAL_MS` | `outbox.poll_interval_ms` | `u64` |
//! | `AUTUMN_OUTBOX__BATCH_SIZE` | `outbox.batch_size` | `usize` |
//! | `AUTUMN_OUTBOX__MAX_ATTEMPTS` | `outbox.max_attempts` | `u32` |
//! | `AUTUMN_OUTBOX__INITIAL_BACKOFF_MS` | `outbox.initial_backoff_ms` | `u64` |
//! | `AUTUMN_OUTBOX__MAX_BACKOFF_MS` | `outbox.max_backoff_ms` | `u64` |
//! | `AUTUMN_OUTBOX__LEASE_MS` | `outbox.lease_ms` | `u64` |
//! | `AUTUMN_OUTBOX__RETENTION_MS` | `outbox.retention_ms` | `u64` |
//! | `AUTUMN_SCHEDULER__BACKEND` | `scheduler.backend` | `in_process` / `postgres` / `sqlite` |
//! | `AUTUMN_RETENTION__SWEEP_INTERVAL` | `retention.sweep_interval` | duration `String` |
//! | `AUTUMN_RETENTION__JOB_HISTORY` | `retention.job_history` | duration `String` |
//! | `AUTUMN_RETENTION__COMMIT_HOOKS` | `retention.commit_hooks` | duration `String` |
//! | `AUTUMN_RETENTION__JOB_TRACKING` | `retention.job_tracking` | duration `String` |
//! | `AUTUMN_RETENTION__IDEMPOTENCY` | `retention.idempotency` | duration `String` |
//! | `AUTUMN_RETENTION__EXPERIMENT_ASSIGNMENTS` | `retention.experiment_assignments` | duration `String` |
//! | `AUTUMN_RETENTION__WEBHOOK_REPLAY` | `retention.webhook_replay` | duration `String` |
//! | `AUTUMN_RETENTION__SESSIONS` | `retention.sessions` | duration `String` |
//! | `AUTUMN_RETENTION__AUDIT_ARCHIVES` | `retention.audit_archives` | duration `String` |
//! | `AUTUMN_RETENTION__CUSTOM_DOMAINS` | `retention.custom_domains` | duration `String` |
//! | `AUTUMN_SCHEDULER__LEASE_TTL_SECS` | `scheduler.lease_ttl_secs` | `u64` |
//! | `AUTUMN_SCHEDULER__REPLICA_ID` | `scheduler.replica_id` | `String` |
//! | `AUTUMN_SCHEDULER__KEY_PREFIX` | `scheduler.key_prefix` | `String` |
//! | `AUTUMN_SECURITY__RATE_LIMIT__ENABLED` | `security.rate_limit.enabled` | `bool` |
//! | `AUTUMN_SECURITY__RATE_LIMIT__REQUESTS_PER_SECOND` | `security.rate_limit.requests_per_second` | `f64` |
//! | `AUTUMN_SECURITY__RATE_LIMIT__BURST` | `security.rate_limit.burst` | `u32` |
//! | `AUTUMN_SECURITY__RATE_LIMIT__TRUST_FORWARDED_HEADERS` | `security.rate_limit.trust_forwarded_headers` | `bool` |
//! | `AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES` | `security.rate_limit.trusted_proxies` | comma-separated `String` |
//! | `AUTUMN_ENV` | active profile | `String` |
//! | `AUTUMN_PROFILE` | active profile (legacy alias) | `String` |
//! | `AUTUMN_SECURITY__UPLOAD__MAX_REQUEST_SIZE_BYTES` | `security.upload.max_request_size_bytes` | `usize` |
//! | `AUTUMN_SECURITY__UPLOAD__MAX_FILE_SIZE_BYTES` | `security.upload.max_file_size_bytes` | `usize` |
//! | `AUTUMN_SECURITY__UPLOAD__ALLOWED_MIME_TYPES` | `security.upload.allowed_mime_types` | comma-separated `String` |
//! | `AUTUMN_SECURITY__UPLOAD__REJECT_ON_CONTENT_TYPE_MISMATCH` | `security.upload.reject_on_content_type_mismatch` | `bool` |
//! | `AUTUMN_SECURITY__FORBIDDEN_RESPONSE` | `security.forbidden_response` | `"403"` or `"404"` |
//! | `AUTUMN_SECURITY__ALLOW_UNAUTHORIZED_REPOSITORY_API` | `security.allow_unauthorized_repository_api` | `bool` |
//! | `AUTUMN_SECURITY__SIGNING_SECRET` | `security.signing_secret.secret` | `String` |
//! | `AUTUMN_SECURITY__WEBHOOKS__REPLAY__BACKEND` | `security.webhooks.replay.backend` | `memory` / `redis` |
//! | `AUTUMN_SECURITY__WEBHOOKS__REPLAY__REDIS__URL` | `security.webhooks.replay.redis.url` | `String` |
//! | `AUTUMN_SECURITY__WEBHOOKS__REPLAY__REDIS__KEY_PREFIX` | `security.webhooks.replay.redis.key_prefix` | `String` |
//! | `AUTUMN_SECURITY__WEBHOOKS__REPLAY__ALLOW_MEMORY_IN_PRODUCTION` | `security.webhooks.replay.allow_memory_in_production` | `bool` |
//! | `AUTUMN_DEV__INSPECTOR_PATH` | `dev.inspector_path` | `String` |
//! | `AUTUMN_DEV__INSPECTOR_CAPACITY` | `dev.inspector_capacity` | `usize` |
//! | `AUTUMN_DEV__INSPECTOR_N_PLUS_ONE_THRESHOLD` | `dev.inspector_n_plus_one_threshold` | `usize` |
//! | `AUTUMN_DEV__DEVTOOLS` | `dev.devtools` | `bool` |
//! | `AUTUMN_DEV__DEVTOOLS_SQL_PARAMS` | `dev.devtools_sql_params` | `"hide"` or `"show"` |
//! | `AUTUMN_DEV__DEVTOOLS_ALLOWED_HOSTS` | `dev.devtools_allowed_hosts` | comma-separated `String` |
//! | `AUTUMN_DEV__DEVTOOLS_EXTENSION_IDS` | `dev.devtools_extension_ids` | comma-separated `String` |
//! | `AUTUMN_OBSERVABILITY__SERVER_TIMING` | `observability.server_timing` | `bool` |
//! | `AUTUMN_COST__ENABLED` | `cost.enabled` | `bool` |
//! | `AUTUMN_COST__DEFER_THRESHOLD` | `cost.defer_threshold` | `f64` |
//! | `AUTUMN_COST__DEFER_RECHECK_SECS` | `cost.defer_recheck_secs` | `u64` |
//! | `AUTUMN_COST__MAX_TENANTS` | `cost.max_tenants` | `usize` |
//! | `AUTUMN_COST__SIGNAL_REFRESH_SECS` | `cost.signal_refresh_secs` | `u64` |
//! | `AUTUMN_COMPRESSION__ENABLED` | `compression.enabled` | `bool` |
//! | `AUTUMN_STORIES__ENABLED` | `stories.enabled` | `bool` |
//! | `AUTUMN_AUTH__LOCKOUT__ENABLED` | `auth.lockout.enabled` | `bool` |
//! | `AUTUMN_AUTH__LOCKOUT__THRESHOLD` | `auth.lockout.threshold` | `i32` |
//! | `AUTUMN_AUTH__LOCKOUT__WINDOW_SECS` | `auth.lockout.window_secs` | `u64` |
//! | `AUTUMN_AUTH__LOCKOUT__COOLOFF_SECS` | `auth.lockout.cooloff_secs` | `u64` |
//! | `AUTUMN_AUTH__MAGIC_LINK__TTL_MINUTES` | `auth.magic_link.ttl_minutes` | `u64` |
//! | `AUTUMN_AUTH__MAGIC_LINK__EMAIL_COOLDOWN_SECS` | `auth.magic_link.email_cooldown_secs` | `u64` |
//! | `AUTUMN_TIME_ZONE__IDENTIFIER` | `time_zone.identifier` | IANA id `String` |
//! | `AUTUMN_FAILURE_CAPTURE__ENABLED` | `failure_capture.enabled` | `bool` |
//! | `AUTUMN_FAILURE_CAPTURE__DIR` | `failure_capture.dir` | `String` |
//! | `AUTUMN_FAILURE_CAPTURE__MAX_BODY_BYTES` | `failure_capture.max_body_bytes` | `usize` |
//! | `AUTUMN_FAILURE_CAPTURE__MAX_CAPSULE_BYTES` | `failure_capture.max_capsule_bytes` | `usize` |
//! | `AUTUMN_FAILURE_CAPTURE__MAX_CAPSULES` | `failure_capture.max_capsules` | `usize` |
//! | `AUTUMN_CLUSTER__ENABLED` | `cluster.enabled` | `bool` |
//! | `AUTUMN_CLUSTER__SECRET` | `cluster.secret` | `SecretString` |
//! | `AUTUMN_CLUSTER__CLUSTER_NAME` | `cluster.cluster_name` | `String` |
//! | `AUTUMN_CLUSTER__BIND_ADDR` | `cluster.bind_addr` | `String` |
//! | `AUTUMN_CLUSTER__ADVERTISE_ADDR` | `cluster.advertise_addr` | `String` |
//! | `AUTUMN_CLUSTER__SEED_PEERS` | `cluster.seed_peers` | comma-separated addresses |
//! | `AUTUMN_CLUSTER__NODE_ID` | `cluster.node_id` | `String` |
//! | `AUTUMN_CLUSTER__PUSH_INTERVAL_MS` | `cluster.push_interval_ms` | `u64` |
//! | `AUTUMN_CLUSTER__SUSPICION_TIMEOUT_MS` | `cluster.suspicion_timeout_ms` | `u64` |
//! | `AUTUMN_CLUSTER__TRANSPORT` | `cluster.transport` | `tcp` or `iroh` |
//! | `AUTUMN_CLUSTER__ACCEPT_ANY_IROH_PEER` | `cluster.accept_any_iroh_peer` | `bool` |
//! | `AUTUMN_IROH__ENABLED` | `iroh.enabled` | `bool` |
//! | `AUTUMN_IROH__SECRET_KEY_PATH` | `iroh.secret_key_path` | path |
//! | `AUTUMN_IROH__BIND_ADDR` | `iroh.bind_addr` | `String` |
//! | `AUTUMN_IROH__RELAY` | `iroh.relay` | `disabled`, `n0`, `custom` or comma-separated URLs |
//! | `AUTUMN_IROH__RELAY_URLS` | `iroh.relay_urls` | comma-separated URLs |
//! | `AUTUMN_IROH__ADDRESS_LOOKUP` | `iroh.address_lookup` | `static` or `n0-dns` |
//! | `AUTUMN_IROH__ALLOWED_PEERS` | `iroh.allowed_peers` | comma-separated endpoint ids |
//! | `AUTUMN_IROH__ALLOW_READABLE_SECRET_KEY` | `iroh.allow_readable_secret_key` | `bool` |
//! | `AUTUMN_IROH__ALLOW_HTTP_RELAY` | `iroh.allow_http_relay` | `bool` |
//! | `AUTUMN_IROH__SERVE_APP` | `iroh.serve_app` | `bool` |
//! | `AUTUMN_IROH__SERVE_APP_TO_ANY_PEER` | `iroh.serve_app_to_any_peer` | `bool` |
//! | `AUTUMN_SHADOW__ENABLED` | `shadow.enabled` | `bool` |
//! | `AUTUMN_SHADOW__TARGET` | `shadow.target` | `String` |
//! | `AUTUMN_SHADOW__SAMPLE_RATE` | `shadow.sample_rate` | `f64` |
//! | `AUTUMN_SHADOW__ROUTES` | `shadow.routes` | comma-separated patterns |
//! | `AUTUMN_SHADOW__TIMEOUT_MS` | `shadow.timeout_ms` | `u64` |
//! | `AUTUMN_SHADOW__MAX_IN_FLIGHT` | `shadow.max_in_flight` | `usize` |
//! | `AUTUMN_SHADOW__MAX_BODY_BYTES` | `shadow.max_body_bytes` | `usize` |
//! | `AUTUMN_SHADOW__MAX_RECORDS` | `shadow.max_records` | `usize` |
//! | `AUTUMN_SHADOW__MAX_SAMPLE_BYTES` | `shadow.max_sample_bytes` | `usize` |
//! | `AUTUMN_FAULT_INJECTION__ENABLED` | `fault_injection.enabled` | `bool` |

use std::collections::BTreeMap;

use serde::Deserialize;

mod value_de;

mod backup;
mod cache;
mod database;
mod defaults;
mod deploy;
mod deprecation;
mod env;
pub(crate) mod env_overrides;
mod error;
mod http_client;
mod jobs;
mod load;
mod loader;
mod ops;
mod realtime;
mod resilience;
mod retention;
mod roles;
mod route_groups;
mod schema;
mod server;
mod services;
mod strict;
mod telemetry;
mod tenancy;
mod tls;

/// Whether this build has the cargo feature a config section needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FeatureBuild {
    /// The feature is compiled in.
    Present,
    /// The feature is compiled out.
    Absent,
}

impl FeatureBuild {
    /// [`Self::Present`] when `present` is true, as from `cfg!(feature = "...")`.
    pub(crate) const fn present_if(present: bool) -> Self {
        if present { Self::Present } else { Self::Absent }
    }
}

pub use self::backup::{
    BackupConfig, OffsiteBackupConfig, OffsiteS3Config, ReplicationConfig, ReplicationS3Config,
};
pub use self::cache::{CacheBackend, CacheConfig, CacheRedisConfig, SchedulerBackend};
#[cfg(feature = "sqlite")]
pub(crate) use self::database::sqlite_url_file;
#[cfg(feature = "db")]
pub(crate) use self::database::{
    ConnectionBackend, SqliteTuning, open_file_limit, open_files_warning, sqlite_open_files,
    total_connections_warning,
};
pub use self::database::{
    DatabaseBackend, DatabaseConfig, DatabaseFleetConfig, FleetMaxOpenPolicy, FleetOwnershipConfig,
    ReadYourWrites, ReplicaFallback, SLOT_COUNT, ShardConfig, ShardSlotAssignment, SlotSpec,
    check_stored_slot_map, database_backend_consistency,
};
pub use self::defaults::{
    DRAIN_MARGIN_SECS, PROD_MIN_ADMISSION_LIMIT, PROD_REQUESTS_PER_POOL_CONNECTION,
};
pub use self::deploy::{
    DeployBakeConfig, DeployConfig, DeployGroup, DeployGroupHost, DeployTlsConfig,
};
pub use self::deprecation::{
    DEPRECATED_CONFIG_KEYS, DeprecatedKey, DeprecationFinding, DeprecationSource,
    deprecated_config_keys, deprecated_env_var_name, detect_deprecated_keys,
    detect_deprecated_keys_for,
};
#[cfg(test)]
use self::env::profile_defaults_as_toml;
pub(crate) use self::env::profile_is_dev;
pub(crate) use self::env::resolve_profile;
pub use self::env::{
    Env, MockEnv, OsEnv, levenshtein, normalize_profile_name, profile_override_file_lookup_names,
    profile_shutdown_defaults,
};
pub use self::env_overrides::apply_deploy_env_overrides;
pub use self::error::ConfigError;
#[cfg(feature = "http-client")]
pub use self::http_client::{AdaptiveThrottleConfig, HttpClientConfig, RetryBudgetConfig};
pub use self::jobs::{
    JobConfig, JobFleetConfig, JobPostgresConfig, JobQueue, JobQueuesConfig, JobRedisConfig,
    JobSqliteConfig, JobTenantsConfig, JobTrackingConfig,
};
#[cfg(feature = "seed")]
pub(crate) use self::load::merge_config_files;
pub use self::loader::{
    ConfigLoader, TomlEnvConfigLoader, deserialize_duration, deserialize_option_duration,
    parse_duration_str,
};
#[cfg(feature = "http-client")]
pub use self::ops::HttpConfig;
#[cfg(feature = "error-reporting")]
pub use self::ops::ReportingConfig;
pub(crate) use self::ops::server_timing_enabled;
pub use self::ops::{
    CostConfig, DevConfig, FailureCaptureConfig, ObservabilityConfig, RobotsConfig, SeoConfig,
};
#[cfg(feature = "cluster")]
pub(crate) use self::realtime::MIN_CLUSTER_SECRET_LEN;
pub use self::realtime::{
    ChannelBackend, ChannelConfig, ChannelRedisConfig, ClusterConfig, ClusterTransport,
    IrohAddressLookup, IrohConfig, IrohRelayMode, RealtimeConfig, parse_iroh_peer,
    parse_iroh_relay, read_iroh_relay,
};
pub use self::resilience::{CircuitBreakerConfig, CircuitBreakerPolicyConfig, ResilienceConfig};
pub use self::retention::RetentionConfig;
pub(crate) use self::roles::is_valid_capability_name;
pub use self::roles::{
    Capability, ParseProcessRoleError, ProcessRole, Role, RoleCapabilities, RoleError, RoleName,
    RoleNameError, RolePreset, resolve_role, validate_role_presets,
};
pub use self::route_groups::{
    RouteGroupsConfig, derive_fleet_tiers, groups_mounted_by_no_preset, is_in_memory_sqlite_target,
    split_role_requires_durable_backend, split_role_requires_file_backed_sqlite,
};
use self::schema::AnyProbe;
pub use self::schema::SchemaDeserializer;
pub use self::server::{
    AdmissionAlgorithm, AdmissionConfig, AdmissionMode, AdmissionPartitionsConfig,
    DEFAULT_ADMISSION_MAX_LIMIT, HttpServerConfig, RequestTimeoutsConfig, ServerConfig,
    UpgradeConfig,
};
#[cfg(feature = "idempotency")]
pub(crate) use self::services::DEFAULT_IDEMPOTENCY_IN_FLIGHT_TTL_SECS;
#[cfg(feature = "db")]
pub(crate) use self::services::OUTBOX_RESERVED_TOPIC_PREFIX;
#[cfg(feature = "db")]
pub(crate) use self::services::is_valid_outbox_topic;
pub use self::services::{
    IdempotencyBackend, IdempotencyConfig, IdempotencyRedisConfig, OpenApiRuntimeConfig,
    OutboxConfig, OutboxDestinationConfig, OutboxInboxConfig, SchedulerConfig,
};
#[cfg(not(feature = "push"))]
pub use self::strict::InertSection;
#[cfg(not(feature = "jwt"))]
pub(crate) use self::strict::JWT_FEATURE_MISSING;
pub(crate) use self::strict::TENANT_HEADER_TRUST_MISSING;
pub use self::telemetry::{
    ActuatorConfig, CompressionConfig, CorsConfig, HealthConfig, LogConfig, LogFormat,
    MetricsConfig, TelemetryConfig, TelemetryProtocol,
};
pub use self::tenancy::{TenancyConfig, TenantHeaderTrust};
pub use self::tls::{
    AcmeConfig, AcmeDirectory, AcmeDnsConfig, AcmeDnsProvider, ClientAuthConfig, ClientAuthMode,
    CustomDomainsConfig, Http3Config, KeyExchange, TlsConfig, san_covers_host,
};

/// Deserialize `T` from a parsed TOML table, with the config deserializer.
///
/// An error names the key path, for example ``in `server.port` ``. Use this
/// and not a typed `from_str` of the toml crate: that call compiles a second
/// reader for `T`.
pub(crate) fn from_table<T: serde::de::DeserializeOwned>(
    table: toml::Table,
) -> Result<T, toml::de::Error> {
    value_de::from_value(toml::Value::Table(table))
}

/// Abstraction for reading environment variables, supporting dependency injection for testing.
use std::sync::OnceLock;

static MACRO_MANIFEST_DIR: OnceLock<String> = OnceLock::new();
static MACRO_IS_DEBUG: OnceLock<bool> = OnceLock::new();

#[doc(hidden)]
pub fn __set_macro_context(manifest_dir: String, is_debug: bool) {
    let _ = MACRO_MANIFEST_DIR.set(manifest_dir);
    let _ = MACRO_IS_DEBUG.set(is_debug);
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AutumnConfig {
    /// Active profile name (e.g., "dev", "prod", "staging").
    /// Resolved at load time, not deserialized from TOML.
    #[serde(skip)]
    pub profile: Option<String>,

    /// HTTP server settings (port, host, shutdown behavior).
    #[serde(default)]
    pub server: ServerConfig,

    /// Push-button VPS deploy settings (`[deploy]` section, issue #1607).
    ///
    /// Operator-facing configuration for `autumn deploy` — the SSH-reachable
    /// target host plus the remote install layout and rollout tuning knobs.
    /// Top-level (not nested under `[server]`) because it describes *where and
    /// how* the app is deployed, not how the running server behaves.
    ///
    /// Absent by default (`None`), so an app that never runs `autumn deploy`
    /// is unaffected. A bare `[deploy]` table is valid at rest — `host` is only
    /// required when a deploy actually runs, enforced by
    /// [`DeployConfig::validate`].
    ///
    /// # Field ordering (load-bearing — do not move below `database`)
    ///
    /// `deploy` is declared here, before [`database`](Self::database), so that
    /// [`get_schema_keys`](Self::get_schema_keys)'s `SchemaDeserializer`
    /// traversal recurses into [`DeployConfig`]'s child keys and the strict
    /// unknown-key validator (`validate_toml` / `server.strict_config` /
    /// `autumn check --config`) rejects a typo like `[deploy] app_dr = "…"`.
    /// `DatabaseConfig` has a `deserialize_with` duration field
    /// (`statement_timeout`, via the untagged [`deserialize_duration`] parser)
    /// whose parser rejects the `SchemaDeserializer`'s placeholder value and
    /// returns an error, which aborts the remainder of `AutumnConfig`'s field
    /// traversal — so any section declared *after* `database` is recorded only
    /// as an opaque root leaf, never descended into. Keeping `deploy` ahead of
    /// `database` sidesteps that abort. The regression guard
    /// `deploy_child_keys_are_strictly_validated` fails if this ordering breaks.
    #[serde(default)]
    pub deploy: Option<DeployConfig>,

    /// Service level objectives (`[[slo]]` tables, issue #3069).
    ///
    /// The app does not read them at run time. `autumn slo generate` and
    /// `autumn deploy` read them. See [`crate::slo`].
    ///
    /// Keep this field above `database`, for the same reason as `deploy`:
    /// strict validation then checks the keys in each table.
    #[serde(default)]
    #[cfg(feature = "slo")]
    pub slo: Vec<crate::slo::SloConfig>,

    /// `[[slo]]` tables, kept so the file stays valid without the `slo`
    /// feature. Nothing reads them.
    #[serde(default)]
    #[cfg(not(feature = "slo"))]
    pub slo: Vec<toml::Value>,

    /// Deterministic replay capsule settings (`[failure_capture]` section,
    /// issue #1598).
    ///
    /// Off by default. When enabled, each failing request is written to disk
    /// as a replayable capsule; see [`FailureCaptureConfig`] and
    /// `docs/guide/failure-capsules.md` (capsules contain real request data —
    /// read the security section before turning this on).
    ///
    /// # Field ordering (load-bearing — do not move below `database`)
    ///
    /// Declared here, before [`database`](Self::database), for the same reason
    /// [`deploy`](Self::deploy) is: `DatabaseConfig`'s `deserialize_with`
    /// duration field aborts the `SchemaDeserializer` traversal, so a section
    /// declared after it is recorded only as an opaque root leaf and strict
    /// unknown-key validation never descends into its children. The regression
    /// guard `failure_capture_child_keys_are_strictly_validated` fails if this
    /// ordering breaks.
    #[serde(default)]
    pub failure_capture: FailureCaptureConfig,

    /// Embedded self-clustering control plane (`[cluster]` section, issue
    /// #1762).
    ///
    /// Off by default. See [`ClusterConfig`] and `docs/guide/clustering.md`.
    ///
    /// # Field ordering (load-bearing — do not move below `database`)
    ///
    /// Declared here, before [`database`](Self::database), for the same reason
    /// [`deploy`](Self::deploy) and [`failure_capture`](Self::failure_capture)
    /// are: `DatabaseConfig`'s
    /// `deserialize_with` duration field aborts the
    /// `SchemaDeserializer` traversal, so a section declared after it is
    /// recorded only as an opaque root leaf and strict unknown-key validation
    /// never descends into its children — a typo like
    /// `[cluster] seed_peer = […]` would then be silently accepted. The
    /// regression guard `cluster_child_keys_are_strictly_validated` fails if
    /// this ordering breaks.
    #[serde(default)]
    pub cluster: ClusterConfig,

    /// One iroh endpoint for the process (`[iroh]` section).
    #[serde(default)]
    pub iroh: IrohConfig,

    /// Live-traffic shadow mirroring and response diffing (`[shadow]` section,
    /// issue #1653).
    ///
    /// Off by default. When enabled, a sampled slice of `GET`/`HEAD` traffic is
    /// replayed against an operator-provided candidate build and the two
    /// responses are diffed; see [`crate::shadow::ShadowConfig`] and
    /// `docs/guide/staged-deploys.md`.
    ///
    /// # Field ordering (load-bearing — do not move below `database`)
    ///
    /// Declared here, before [`database`](Self::database), for the same reason
    /// [`deploy`](Self::deploy) and `cluster` are: `DatabaseConfig`'s
    /// `deserialize_with` duration field can abort the `SchemaDeserializer`
    /// traversal, and a section it never descends into is recorded only as an
    /// opaque root leaf — so a typo like `[shadow] targt = "…"` would be
    /// silently accepted and the mirror would never run. The regression guard
    /// `shadow_child_keys_are_strictly_validated` fails if this ordering breaks.
    #[serde(default)]
    pub shadow: crate::shadow::ShadowConfig,

    /// App-metric registry limits (`[metrics]` section).
    ///
    /// The cardinality caps the call-site metrics facade
    /// ([`crate::metrics`], #1378) enforces on an app's own instruments.
    /// Every key defaults to the value the facade shipped with, so an app
    /// with no `[metrics]` section behaves exactly as before.
    ///
    /// # Field ordering (load-bearing — do not move below `database`)
    ///
    /// Declared here, before [`database`](Self::database), for the same reason
    /// [`deploy`](Self::deploy), `cluster` and [`shadow`](Self::shadow) are:
    /// `DatabaseConfig`'s `deserialize_with` duration field aborts the
    /// `SchemaDeserializer` traversal, so a section declared after it is
    /// recorded only as an opaque root leaf and strict unknown-key validation
    /// never descends into its children — a typo like
    /// `[metrics] max_serie_per_metric = 500` would then be silently accepted
    /// and the cap the operator meant to raise would stay at its default. The
    /// regression guard `metrics_child_keys_are_strictly_validated` fails if
    /// this ordering breaks.
    #[serde(default)]
    pub metrics: MetricsConfig,

    /// Staging fault injection (`[fault_injection]` section, issue #3071).
    ///
    /// Off by default. Refused in `prod` unless `allow_in_production = true`.
    /// See [`crate::fault_injection`] and `docs/guide/fault-injection.md`.
    ///
    /// Keep this field above `database`, for the same reason as `shadow`:
    /// strict validation then checks the keys. The regression guard is
    /// `fault_injection_child_keys_are_strictly_validated`.
    #[serde(default)]
    pub fault_injection: crate::fault_injection::FaultInjectionConfig,

    /// Database connection settings (URL, pool size, timeouts).
    #[serde(default)]
    pub database: DatabaseConfig,

    /// Logging configuration (level, format).
    #[serde(default)]
    pub log: LogConfig,

    /// Telemetry configuration (OTLP tracing and service metadata).
    #[serde(default)]
    pub telemetry: TelemetryConfig,

    /// Health check endpoint settings.
    #[serde(default)]
    pub health: HealthConfig,

    /// Actuator endpoint settings.
    #[serde(default)]
    pub actuator: ActuatorConfig,

    /// CORS (Cross-Origin Resource Sharing) settings.
    #[serde(default)]
    pub cors: CorsConfig,

    /// Session management settings.
    #[serde(default)]
    pub session: crate::session::SessionConfig,

    /// Cache backend settings.
    #[serde(default)]
    pub cache: CacheConfig,

    /// Row-level multi-tenancy settings.
    #[serde(default)]
    pub tenancy: TenancyConfig,

    /// Web Push settings (`[push]` section, issue #1392).
    ///
    /// Absent by default. The VAPID key it names is loaded and validated once
    /// at boot — a key that is present but unusable fails the boot rather than
    /// leaving the app running with push silently dead. See
    /// [`crate::push::PushConfig`] and `docs/guide/web-push.md`.
    #[serde(default)]
    #[cfg(feature = "push")]
    pub push: crate::push::PushConfig,

    /// The `[push]` table, kept so the file stays valid without the `push`
    /// feature. An `AUTUMN_PUSH__*` variable also sets it. The boot fails when
    /// it is set: see [`validate_push`](Self::validate_push).
    #[serde(default)]
    #[cfg(not(feature = "push"))]
    pub push: Option<InertSection>,

    /// HTTP idempotency-key middleware settings.
    #[serde(default)]
    pub idempotency: IdempotencyConfig,

    /// Real-time channel backend settings.
    #[serde(default)]
    pub channels: ChannelConfig,

    /// WebSocket limits. See [`RealtimeConfig`].
    #[serde(default)]
    pub realtime: RealtimeConfig,

    /// Background job backend and runtime settings.
    #[serde(default)]
    pub jobs: JobConfig,

    /// Transactional outbox relay settings (issue #3062).
    #[serde(default)]
    pub outbox: OutboxConfig,

    /// Scheduled task coordination backend settings.
    #[serde(default)]
    pub scheduler: SchedulerConfig,

    /// Process role: a built-in role (`combined`, `web`, `worker`) or the
    /// name of a `[roles.<name>]` preset. Defaults to
    /// [`ProcessRole::Combined`], so existing single-process deployments are
    /// unaffected. Also settable via the flat `AUTUMN_ROLE` env var. Resolve
    /// it with [`resolve_role`](Self::resolve_role).
    #[serde(default)]
    pub role: RoleName,

    /// Named role presets, `[roles.<name>]` (#3543). Each one is a built-in
    /// base plus role-shaped overrides. See [`RolePreset`].
    #[serde(default)]
    pub roles: BTreeMap<String, RolePreset>,

    /// The route groups of the app, for `autumn doctor` (#3544). The runtime
    /// does not read it. See [`RouteGroupsConfig`].
    #[serde(default)]
    pub route_groups: RouteGroupsConfig,

    /// Authentication settings.
    #[serde(default)]
    pub auth: crate::auth::AuthConfig,

    /// Security settings (headers, CSRF).
    #[serde(default)]
    pub security: crate::security::config::SecurityConfig,

    /// Internationalization settings (default locale, supported locales,
    /// fallback chain). Populated from the `[i18n]` block in
    /// `autumn.toml`.
    #[cfg(feature = "i18n")]
    #[serde(default)]
    pub i18n: crate::i18n::I18nConfig,

    /// Per-user time zone settings (`[time_zone]` block in `autumn.toml`).
    ///
    /// Controls the default IANA zone and the source resolution chain for the
    /// [`TimeZone`](crate::time_zone::TimeZone) extractor.
    ///
    /// # Example
    ///
    /// ```toml
    /// [time_zone]
    /// identifier = "America/New_York"
    /// ```
    #[serde(default)]
    pub time_zone: crate::time_zone::TimeZoneConfig,
    /// Pluggable file storage configuration. Honored only when the
    /// `storage` cargo feature is enabled.
    #[cfg(feature = "storage")]
    #[serde(default)]
    pub storage: crate::storage::StorageConfig,

    /// Offsite database-backup destination (`[backup]` section, issue #1619).
    ///
    /// Composes the verified local-backup artifact (issue #1595) with an
    /// S3-compatible offsite destination. Always present (not feature-gated) so
    /// every autumn-web build recognizes `[backup.offsite]` — a strict-config app
    /// compiled without the `storage` feature still accepts its own `[backup]`
    /// keys. The offsite upload client lives in the CLI and needs no storage
    /// feature.
    #[serde(default)]
    pub backup: BackupConfig,
    /// Continuous `SQLite` replication (`[replication]` section, issue #1628).
    ///
    /// `None` (the default) means the section is absent and nothing is
    /// replicated. Boxed so an app that never replicates costs one pointer in
    /// the app-run future rather than the whole section inline.
    #[serde(default)]
    pub replication: Option<Box<ReplicationConfig>>,
    /// Transactional email settings.
    #[cfg(feature = "mail")]
    #[serde(default)]
    pub mail: crate::mail::MailConfig,
    /// `OpenAPI` spec runtime exposure settings.
    ///
    /// Controls whether the generated `OpenAPI` spec is served at runtime
    /// and at which path. Use `[openapi] enabled = false` in `autumn.toml`
    /// to suppress the spec endpoint in production.
    #[serde(default, rename = "openapi")]
    pub openapi_runtime: OpenApiRuntimeConfig,

    /// Encrypted credentials store loaded from `config/credentials/<env>.toml.enc`.
    ///
    /// Empty when no credentials file exists (existing apps continue to boot unchanged).
    /// Prefer using `config.credentials().get::<String>("stripe_key")` for type-safe access.
    #[serde(skip)]
    pub credentials: crate::credentials::CredentialsStore,

    /// Outbound HTTP settings (`[http]` section in `autumn.toml`).
    ///
    /// The nested `[http.client]` sub-table configures the outbound client.
    #[cfg(feature = "http-client")]
    #[serde(default, rename = "http")]
    pub http: HttpConfig,

    /// Developer-experience settings (`[dev]` section in `autumn.toml`).
    ///
    /// Controls the request inspector and other dev-only features.
    /// These settings have no effect outside the `dev` profile.
    #[serde(default)]
    pub dev: DevConfig,

    /// Widget story gallery settings (`[stories]` section in `autumn.toml`).
    ///
    /// Off by default; opt-in per profile (e.g. `[profile.dev.stories]
    /// enabled = true` for a dev-only gallery, or a prod profile for a
    /// public showcase). See `docs/guide/stories.md`.
    #[cfg(feature = "maud")]
    #[serde(default)]
    pub stories: crate::stories::StoriesConfig,

    /// Error-reporting settings (`[reporting]` section in `autumn.toml`).
    ///
    /// Controls delivery of panic + 5xx [`ErrorEvent`](crate::reporting::ErrorEvent)s
    /// to registered reporters. Honored only when the `error-reporting` cargo
    /// feature is enabled.
    #[cfg(feature = "error-reporting")]
    #[serde(default)]
    pub reporting: ReportingConfig,

    /// Response compression settings (`[compression]` section in `autumn.toml`).
    ///
    /// Compression is **off by default**. Enable with:
    /// ```toml
    /// [compression]
    /// enabled = true
    /// ```
    /// or via `AUTUMN_COMPRESSION__ENABLED=true`.
    #[serde(default)]
    pub compression: CompressionConfig,

    /// Bot protection / CAPTCHA settings (`[bot_protection]` section in `autumn.toml`).
    ///
    /// Requires a CAPTCHA token on mutating requests (POST/PUT/PATCH/DELETE) to
    /// protect public-facing forms against automated abuse.
    ///
    /// # Example
    ///
    /// ```toml
    /// [bot_protection]
    /// enabled    = true
    /// provider   = "turnstile"      # "turnstile" (default) or "hcaptcha"
    /// site_key   = "0x4AAAA..."     # public key — safe to commit
    /// secret_key = "..."            # private key — use env var!
    /// dev_bypass = false
    /// ```
    #[serde(default)]
    pub bot_protection: crate::security::captcha::BotProtectionConfig,

    /// Resilience settings (circuit breakers, fallbacks).
    #[serde(default)]
    pub resilience: ResilienceConfig,

    /// SEO settings (`[seo]` section in `autumn.toml`).
    ///
    /// Controls sitemap generation, robots.txt behavior, and canonical URL
    /// computation. See [`crate::seo`] for the full surface.
    ///
    /// # Example `autumn.toml`
    ///
    /// ```toml
    /// [seo]
    /// base_url = "https://example.com"
    ///
    /// [seo.robots]
    /// additional_rules = ["Disallow: /admin"]
    /// ```
    #[serde(default)]
    pub seo: SeoConfig,

    /// Agent readiness (AEO) settings (`[aeo]` in `autumn.toml`).
    ///
    /// On by default. See [`crate::aeo`] and `docs/guide/aeo.md`.
    #[serde(default)]
    pub aeo: crate::aeo::AeoConfig,

    /// Observability settings (`[observability]` section in `autumn.toml`).
    ///
    /// Controls opt-in framework-emitted telemetry that supplements the
    /// access log — currently the `Server-Timing` response header. See
    /// [`ObservabilityConfig`] and `docs/guide/observability/server-timing.md`.
    #[serde(default)]
    pub observability: ObservabilityConfig,

    /// Cost accounting and deferral settings (`[cost]` section in
    /// `autumn.toml`, issue #1720). See [`CostConfig`] and `docs/guide/cost.md`.
    #[serde(default)]
    pub cost: CostConfig,

    #[cfg(feature = "alerts")]
    /// Operator alerts settings (`[alerts]` section in `autumn.toml`).
    ///
    /// Configure an operator email and/or a webhook URL to receive alerts for
    /// built-in failure conditions (dead-lettered jobs, Down health indicators,
    /// 5xx-rate spikes, scheduled-task failures) with zero application code.
    /// See [`crate::alerts::AlertConfig`] and `docs/guide/operator-alerts.md`.
    ///
    /// Boxed so the large `[alerts]` struct is stored behind a pointer rather
    /// than inline in `AutumnConfig`: `AutumnConfig` is held by value on the
    /// `app().run()` stack frame across await points, and inlining
    /// `AlertConfig` (many `Option<String>` destinations + tuning knobs) grew
    /// that future past the `clippy::large_futures` threshold. `Box<T>` keeps
    /// `Default`/`Deserialize` (both hold when `T` does), and field
    /// reads/writes still work through `Deref`/`DerefMut`.
    #[serde(default)]
    pub alerts: Box<crate::alerts::AlertConfig>,

    /// The `[alerts]` table, kept so the file stays valid without the
    /// `alerts` feature. Nothing reads it.
    #[serde(default)]
    #[cfg(not(feature = "alerts"))]
    pub alerts: Option<toml::Value>,

    /// Unified data-retention policy for framework-owned data
    /// (`[retention]` section in `autumn.toml`, issue #1605).
    ///
    /// One retention window per framework-owned dataset (job history, job
    /// tracking, idempotency records, experiment assignments, webhook replay
    /// markers, sessions, audit archives). Every window is unset by default,
    /// which preserves today's behavior exactly. See [`RetentionConfig`] and
    /// `docs/guide/data-retention.md`.
    #[serde(default)]
    pub retention: RetentionConfig,
}

#[cfg(test)]
mod tests;
