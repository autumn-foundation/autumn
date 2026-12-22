//! A durable [`OutboundWebhookHandler`] on the app database (issue #3062).
//!
//! Subscriptions and delivery logs live in two tables, so they survive a
//! restart and all replicas see them. Postgres and `SQLite`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use crate::time::Timestamp;
use diesel::OptionalExtension as _;
use diesel::sql_types::{BigInt, Bool, Integer, Nullable, Text};
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{RunQueryDsl as _, SimpleAsyncConnection as _};

use super::{
    OutboundWebhookHandler, WebhookDeliveryId, WebhookDeliveryLog, WebhookSubscription,
    WebhookSubscriptionId, WebhookSubscriptionStatus,
};
use crate::db::RuntimeConnection;
use crate::db::cached_sql::cached;
use crate::{AutumnError, AutumnResult};

/// The newest DLQ logs that `get_dlq_logs` reads.
const DLQ_READ_LIMIT: usize = 1_000;

/// Ids per statement in `get_delivery_logs_by_id` on Postgres. A relay asks
/// for one id per subscription of the topic; the chunk only bounds the array
/// of a very wide fan-out.
#[cfg(not(feature = "sqlite"))]
const LOG_READ_CHUNK: usize = 10_000;

/// Consecutive failures that move an active subscription to `Failed`.
/// The in-memory store uses the same limit.
const FAILURE_LIMIT: i32 = 50;

/// DDL of the webhook tables. It is valid on Postgres and on `SQLite`.
///
/// [`SqlOutboundWebhookStore::ensure_schema`] applies it. If the database
/// role of the app cannot run `CREATE TABLE`, apply it before the deploy.
///
/// `secret` holds the signing secret of each subscription. Limit read access
/// to this table.
pub const WEBHOOK_SCHEMA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS autumn_webhook_subscriptions (
    id                   TEXT    PRIMARY KEY,
    target_url           TEXT    NOT NULL,
    event_topics         TEXT    NOT NULL,
    secret               TEXT    NOT NULL,
    status               TEXT    NOT NULL,
    consecutive_failures INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS autumn_webhook_deliveries (
    id              TEXT    PRIMARY KEY,
    subscription_id TEXT    NOT NULL,
    topic           TEXT    NOT NULL,
    payload         TEXT    NOT NULL,
    request_headers TEXT    NOT NULL,
    response_status INTEGER,
    response_body   TEXT,
    elapsed_ms      BIGINT  NOT NULL,
    attempt         INTEGER NOT NULL,
    max_attempts    INTEGER NOT NULL,
    is_dlq          BOOLEAN NOT NULL,
    last_error      TEXT,
    logged_at       BIGINT  NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_autumn_webhook_deliveries_dlq
    ON autumn_webhook_deliveries (logged_at)
    WHERE is_dlq;
CREATE INDEX IF NOT EXISTS idx_autumn_webhook_deliveries_delivered
    ON autumn_webhook_deliveries (logged_at)
    WHERE NOT is_dlq AND response_status BETWEEN 200 AND 299;";

#[cfg(not(feature = "sqlite"))]
const SCHEMA_LOCK_KEY: i64 = 0x0A17_0B0C_0001_3062;

/// The index `purge_deliveries_before` reads, for tables made before it
/// existed. Its predicate is the purge's, so it holds only delivered logs.
#[cfg(not(feature = "sqlite"))]
const DELIVERED_INDEX_SQL: &str = "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_autumn_webhook_deliveries_delivered \
     ON autumn_webhook_deliveries (logged_at) \
     WHERE NOT is_dlq AND response_status BETWEEN 200 AND 299";

/// Add the delivered-logs index to tables made before it existed (Postgres).
///
/// Without it the purge reads the whole delivery log to find the expired
/// slice. The build is `CONCURRENTLY`, so it blocks no writes.
/// [`SqlOutboundWebhookStore::ensure_schema`] runs it in a background task,
/// because the build waits for older transactions on the table and must not
/// delay boot. A role that cannot create indexes keeps working, only slower:
/// the failure is a warning. After a failed build, drop the invalid
/// `idx_autumn_webhook_deliveries_delivered` and restart.
#[cfg(not(feature = "sqlite"))]
async fn build_delivered_index(pool: &Pool<RuntimeConnection>) -> Result<(), String> {
    let mut conn = pool.get().await.map_err(|error| error.to_string())?;
    let present =
        crate::outbox::tables_exist(&mut conn, &["idx_autumn_webhook_deliveries_delivered"])
            .await
            .map_err(|error| error.to_string())?;
    if present {
        return Ok(());
    }
    conn.batch_execute(DELIVERED_INDEX_SQL)
        .await
        .map_err(|error| error.to_string())
}

const UPSERT_SUBSCRIPTION_SQL: &str = "INSERT INTO autumn_webhook_subscriptions \
     (id, target_url, event_topics, secret, status, consecutive_failures) \
     VALUES ($1, $2, $3, $4, $5, $6) \
     ON CONFLICT (id) DO UPDATE SET target_url = excluded.target_url, \
       event_topics = excluded.event_topics, secret = excluded.secret, \
       status = excluded.status, consecutive_failures = excluded.consecutive_failures";

const SUBSCRIPTION_COLUMNS: &str =
    "id, target_url, event_topics, secret, status, consecutive_failures";

const UPSERT_LOG_SQL: &str = "INSERT INTO autumn_webhook_deliveries \
     (id, subscription_id, topic, payload, request_headers, response_status, response_body, \
      elapsed_ms, attempt, max_attempts, is_dlq, last_error, logged_at) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
     ON CONFLICT (id) DO UPDATE SET subscription_id = excluded.subscription_id, \
       topic = excluded.topic, payload = excluded.payload, \
       request_headers = excluded.request_headers, \
       response_status = excluded.response_status, response_body = excluded.response_body, \
       elapsed_ms = excluded.elapsed_ms, attempt = excluded.attempt, \
       max_attempts = excluded.max_attempts, is_dlq = excluded.is_dlq, \
       last_error = excluded.last_error, logged_at = excluded.logged_at";

const LOG_COLUMNS: &str = "id, subscription_id, topic, payload, request_headers, \
     response_status, response_body, elapsed_ms, attempt, max_attempts, is_dlq, last_error, \
     logged_at";

/// Added to `UPSERT_LOG_SQL` for an outcome. It skips the writes that
/// [`log_delivery_ignores`](super::log_delivery_ignores) names: a write to a
/// 2xx log, and a repeated or stale failure.
const SKIP_IGNORED_SQL: &str = " WHERE \
     (autumn_webhook_deliveries.response_status IS NULL \
       OR autumn_webhook_deliveries.response_status NOT BETWEEN 200 AND 299) \
     AND NOT ((excluded.response_status IS NULL \
         OR excluded.response_status NOT BETWEEN 200 AND 299) \
       AND ((autumn_webhook_deliveries.attempt = excluded.attempt \
           AND autumn_webhook_deliveries.is_dlq = excluded.is_dlq \
           AND (autumn_webhook_deliveries.response_status IS NOT NULL \
             OR autumn_webhook_deliveries.last_error IS NOT NULL)) \
         OR (excluded.attempt < autumn_webhook_deliveries.attempt \
           AND NOT (autumn_webhook_deliveries.is_dlq AND NOT excluded.is_dlq \
             AND excluded.response_status IS NULL AND excluded.last_error IS NULL))))";

const RESET_FAILURES_SQL: &str = "UPDATE autumn_webhook_subscriptions \
     SET consecutive_failures = 0 WHERE id = $1";

const FAILURE_SQL: &str = "UPDATE autumn_webhook_subscriptions \
     SET consecutive_failures = consecutive_failures + 1, \
         status = CASE WHEN consecutive_failures + 1 >= $1 THEN 'failed' ELSE status END \
     WHERE id = $2 AND status = 'active'";

/// Every successful delivery runs this. The last condition skips a row it
/// would leave unchanged, so a healthy subscription is not rewritten and
/// its row is not locked until the delivery's transaction commits.
const REACTIVATE_SQL: &str = "UPDATE autumn_webhook_subscriptions \
     SET consecutive_failures = 0, \
         status = CASE WHEN status = 'failed' THEN 'active' ELSE status END \
     WHERE id = $1 AND (consecutive_failures <> 0 OR status = 'failed')";

fn sql(pg: &str) -> String {
    crate::backend_select! {
        pg => { pg.to_owned() },
        sqlite => { crate::outbox::to_sqlite_placeholders(pg) },
    }
}

fn db_error(context: &str, error: &dyn std::fmt::Display) -> AutumnError {
    AutumnError::internal_server_error_msg(format!("webhook store {context}: {error}"))
}

#[derive(diesel::QueryableByName)]
struct SubscriptionRow {
    #[diesel(sql_type = Text)]
    id: String,
    #[diesel(sql_type = Text)]
    target_url: String,
    #[diesel(sql_type = Text)]
    event_topics: String,
    #[diesel(sql_type = Text)]
    secret: String,
    #[diesel(sql_type = Text)]
    status: String,
    #[diesel(sql_type = Integer)]
    consecutive_failures: i32,
}

impl SubscriptionRow {
    fn into_subscription(self) -> AutumnResult<WebhookSubscription> {
        Ok(WebhookSubscription {
            event_topics: serde_json::from_str(&self.event_topics)
                .map_err(|error| db_error("event_topics", &error))?,
            status: parse_status(&self.status)?,
            consecutive_failures: u32::try_from(self.consecutive_failures).unwrap_or(0),
            id: self.id.into(),
            target_url: self.target_url,
            secret: self.secret,
        })
    }
}

#[derive(diesel::QueryableByName)]
struct LogRow {
    #[diesel(sql_type = Text)]
    id: String,
    #[diesel(sql_type = Text)]
    subscription_id: String,
    #[diesel(sql_type = Text)]
    topic: String,
    #[diesel(sql_type = Text)]
    payload: String,
    #[diesel(sql_type = Text)]
    request_headers: String,
    #[diesel(sql_type = Nullable<Integer>)]
    response_status: Option<i32>,
    #[diesel(sql_type = Nullable<Text>)]
    response_body: Option<String>,
    #[diesel(sql_type = BigInt)]
    elapsed_ms: i64,
    #[diesel(sql_type = Integer)]
    attempt: i32,
    #[diesel(sql_type = Integer)]
    max_attempts: i32,
    #[diesel(sql_type = Bool)]
    is_dlq: bool,
    #[diesel(sql_type = Nullable<Text>)]
    last_error: Option<String>,
    #[diesel(sql_type = BigInt)]
    logged_at: i64,
}

impl LogRow {
    fn into_log(self) -> AutumnResult<WebhookDeliveryLog> {
        Ok(WebhookDeliveryLog {
            request_headers: serde_json::from_str::<HashMap<String, String>>(&self.request_headers)
                .map_err(|error| db_error("request_headers", &error))?,
            response_status: self
                .response_status
                .and_then(|status| u16::try_from(status).ok()),
            elapsed_ms: u64::try_from(self.elapsed_ms).unwrap_or(0),
            attempt: u32::try_from(self.attempt).unwrap_or(0),
            max_attempts: u32::try_from(self.max_attempts).unwrap_or(0),
            timestamp: Timestamp::from_millisecond(self.logged_at).unwrap_or(Timestamp::MIN),
            id: self.id.into(),
            subscription_id: self.subscription_id.into(),
            topic: self.topic,
            payload: self.payload,
            response_body: self.response_body,
            is_dlq: self.is_dlq,
            last_error: self.last_error,
        })
    }
}

fn parse_status(status: &str) -> AutumnResult<WebhookSubscriptionStatus> {
    match status {
        "active" => Ok(WebhookSubscriptionStatus::Active),
        "disabled" => Ok(WebhookSubscriptionStatus::Disabled),
        "failed" => Ok(WebhookSubscriptionStatus::Failed),
        other => Err(db_error("status", &format!("unknown status {other:?}"))),
    }
}

/// The delivery outcome a log records, for the failure counter.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Success,
    Failure,
    Pending,
}

const fn outcome(log: &WebhookDeliveryLog) -> Outcome {
    match log.response_status {
        Some(status) if status >= 200 && status < 300 => Outcome::Success,
        Some(_) => Outcome::Failure,
        None if log.last_error.is_some() => Outcome::Failure,
        None => Outcome::Pending,
    }
}

/// `true` when [`log_with_outcome`] reads the stored log before it writes.
///
/// Only a failure uses the stored log: it decides whether the failure is new
/// or one the counter already holds. A success resets the counter and a
/// pending log leaves it alone, so neither needs the read. The upsert's own
/// condition (`SKIP_IGNORED_SQL`) still checks the stored row for them.
const fn reads_stored_log(log: &WebhookDeliveryLog) -> bool {
    matches!(outcome(log), Outcome::Failure)
}

/// A durable [`OutboundWebhookHandler`] on the app database.
///
/// Call [`ensure_schema`](Self::ensure_schema) once at boot, or apply
/// [`WEBHOOK_SCHEMA_SQL`] yourself. The failure counter follows the
/// in-memory store: 50 failures in a row move a subscription to `Failed`.
#[derive(Clone)]
pub struct SqlOutboundWebhookStore {
    pool: Pool<RuntimeConnection>,
}

impl std::fmt::Debug for SqlOutboundWebhookStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlOutboundWebhookStore")
            .finish_non_exhaustive()
    }
}

impl SqlOutboundWebhookStore {
    /// A store on `pool`.
    #[must_use]
    pub const fn new(pool: Pool<RuntimeConnection>) -> Self {
        Self { pool }
    }

    async fn conn(
        &self,
    ) -> AutumnResult<diesel_async::pooled_connection::deadpool::Object<RuntimeConnection>> {
        self.pool
            .get()
            .await
            .map_err(|error| db_error("connection", &error))
    }

    /// Create the tables if they do not exist.
    ///
    /// # Errors
    ///
    /// Returns an error when the DDL fails.
    pub async fn ensure_schema(&self) -> AutumnResult<()> {
        let mut conn = self.conn().await?;
        let ddl = crate::backend_select! {
            pg => {
                // No DDL when the tables exist: the app role can lack the
                // rights to create or own them.
                let tables = ["autumn_webhook_subscriptions", "autumn_webhook_deliveries"];
                if crate::outbox::tables_exist(&mut conn, &tables).await? {
                    // Off the startup path: the build waits for every older
                    // transaction on the table, however long that takes.
                    // The build holds a pooled connection the whole time. A pool
                    // of one has none to spare.
                    if self.pool.status().max_size < 2 {
                        tracing::warn!(
                            "pool too small to build idx_autumn_webhook_deliveries_delivered in \
                             the background; run `{DELIVERED_INDEX_SQL}` by hand to speed up \
                             purge_deliveries_before"
                        );
                        return Ok(());
                    }
                    let pool = self.pool.clone();
                    tokio::spawn(async move {
                        if let Err(error) = build_delivered_index(&pool).await {
                            tracing::warn!(%error, "could not build idx_autumn_webhook_deliveries_delivered; purge_deliveries_before reads the whole delivery log");
                        }
                    });
                    return Ok(());
                }
                format!("SELECT pg_advisory_xact_lock({SCHEMA_LOCK_KEY});\n{WEBHOOK_SCHEMA_SQL}")
            },
            sqlite => { WEBHOOK_SCHEMA_SQL.to_owned() },
        };
        conn.batch_execute(&ddl)
            .await
            .map_err(|error| db_error("schema", &error))
    }

    /// Delete delivered (2xx) logs older than `cutoff`. Returns the number of
    /// deleted rows. Nothing calls it for you: the table grows until you call
    /// it.
    ///
    /// It keeps every other log. A pending or retrying delivery job reads its
    /// log, so a queue backlog older than `cutoff` must not lose it. DLQ logs
    /// stay for replay. Logs of deliveries skipped for a disabled or failed
    /// subscription also stay: delete them yourself if you need to.
    ///
    /// # Errors
    ///
    /// Returns an error when the delete fails.
    pub async fn purge_deliveries_before(&self, cutoff: Timestamp) -> AutumnResult<usize> {
        diesel::sql_query(sql(
            "DELETE FROM autumn_webhook_deliveries WHERE logged_at < $1 AND NOT is_dlq \
             AND response_status BETWEEN 200 AND 299",
        ))
        .bind::<BigInt, _>(cutoff.as_millisecond())
        .execute(&mut self.conn().await?)
        .await
        .map_err(|error| db_error("purge", &error))
    }

    /// Insert or replace a subscription.
    ///
    /// # Errors
    ///
    /// Returns an error when the write fails.
    pub async fn create_subscription(
        &self,
        sub: WebhookSubscription,
    ) -> AutumnResult<WebhookSubscription> {
        let topics =
            serde_json::to_string(&sub.event_topics).map_err(|error| db_error("topics", &error))?;
        diesel::sql_query(sql(UPSERT_SUBSCRIPTION_SQL))
            .bind::<Text, _>(&sub.id)
            .bind::<Text, _>(&sub.target_url)
            .bind::<Text, _>(topics)
            .bind::<Text, _>(&sub.secret)
            .bind::<Text, _>(sub.status.as_str())
            .bind::<Integer, _>(i32::try_from(sub.consecutive_failures).unwrap_or(i32::MAX))
            .execute(&mut self.conn().await?)
            .await
            .map_err(|error| db_error("subscription write", &error))?;
        Ok(sub)
    }

    /// The newest `limit` delivery logs.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn get_delivery_logs(&self, limit: usize) -> AutumnResult<Vec<WebhookDeliveryLog>> {
        self.load_logs(
            &format!("SELECT {LOG_COLUMNS} FROM autumn_webhook_deliveries ORDER BY logged_at DESC LIMIT $1"),
            limit,
        )
        .await
    }

    async fn load_logs(&self, query: &str, limit: usize) -> AutumnResult<Vec<WebhookDeliveryLog>> {
        diesel::sql_query(sql(query))
            .bind::<BigInt, _>(i64::try_from(limit).unwrap_or(i64::MAX))
            .load::<LogRow>(&mut self.conn().await?)
            .await
            .map_err(|error| db_error("log read", &error))?
            .into_iter()
            .map(LogRow::into_log)
            .collect()
    }

    async fn write_log(&self, log: &WebhookDeliveryLog) -> AutumnResult<()> {
        let mut conn = self.conn().await?;
        write_log_on(&mut conn, log, UPSERT_LOG_SQL).await?;
        Ok(())
    }

    /// Run `query`, one of the subscription `UPDATE` constants, for `id`.
    async fn update_subscription(
        &self,
        query: &'static str,
        id: &WebhookSubscriptionId,
    ) -> AutumnResult<()> {
        cached(diesel::sql_query(sql(query)).bind::<Text, _>(id))
            .execute(&mut self.conn().await?)
            .await
            .map_err(|error| db_error("subscription update", &error))?;
        Ok(())
    }

    async fn subscription(
        &self,
        id: &WebhookSubscriptionId,
    ) -> AutumnResult<Option<WebhookSubscription>> {
        cached(
            diesel::sql_query(sql(&format!(
                "SELECT {SUBSCRIPTION_COLUMNS} FROM autumn_webhook_subscriptions WHERE id = $1"
            )))
            .bind::<Text, _>(id),
        )
        .get_result::<SubscriptionRow>(&mut self.conn().await?)
        .await
        .optional()
        .map_err(|error| db_error("subscription read", &error))?
        .map(SubscriptionRow::into_subscription)
        .transpose()
    }
}

/// Upsert `log` on `conn` with `upsert` and return the number of changed
/// rows. `upsert` is `UPSERT_LOG_SQL`, alone or with `SKIP_IGNORED_SQL`: the
/// connection keeps the prepared statement of each.
async fn write_log_on(
    conn: &mut RuntimeConnection,
    log: &WebhookDeliveryLog,
    upsert: &str,
) -> AutumnResult<usize> {
    let headers =
        serde_json::to_string(&log.request_headers).map_err(|error| db_error("headers", &error))?;
    cached(
        diesel::sql_query(sql(upsert))
            .bind::<Text, _>(&log.id)
            .bind::<Text, _>(&log.subscription_id)
            .bind::<Text, _>(&log.topic)
            .bind::<Text, _>(&log.payload)
            .bind::<Text, _>(headers)
            .bind::<Nullable<Integer>, _>(log.response_status.map(i32::from))
            .bind::<Nullable<Text>, _>(log.response_body.as_deref())
            .bind::<BigInt, _>(i64::try_from(log.elapsed_ms).unwrap_or(i64::MAX))
            .bind::<Integer, _>(i32::try_from(log.attempt).unwrap_or(i32::MAX))
            .bind::<Integer, _>(i32::try_from(log.max_attempts).unwrap_or(i32::MAX))
            .bind::<Bool, _>(log.is_dlq)
            .bind::<Nullable<Text>, _>(log.last_error.as_deref())
            .bind::<BigInt, _>(log.timestamp.as_millisecond()),
    )
    .execute(conn)
    .await
    .map_err(|error| db_error("log write", &error))
}

/// Every active subscription, in id order. `get_subscriptions` filters the
/// topic in Rust.
async fn load_active_subscriptions(
    conn: &mut RuntimeConnection,
) -> AutumnResult<Vec<SubscriptionRow>> {
    cached(diesel::sql_query(format!(
        "SELECT {SUBSCRIPTION_COLUMNS} FROM autumn_webhook_subscriptions \
         WHERE status = 'active' ORDER BY id"
    )))
    .load::<SubscriptionRow>(conn)
    .await
    .map_err(|error| db_error("subscription read", &error))
}

/// Write `log` and its failure-counter outcome in one transaction, so the
/// two cannot disagree after a crash. Returns `true` when this log moved the
/// subscription to `Failed`.
async fn log_with_outcome(
    conn: &mut RuntimeConnection,
    log: &WebhookDeliveryLog,
) -> AutumnResult<bool> {
    use scoped_futures::ScopedFutureExt as _;
    crate::db::scoped_transaction(conn, |conn| {
        async move {
            let counted = if reads_stored_log(log) {
                let stored = cached(
                    diesel::sql_query(sql(&format!(
                        "SELECT {LOG_COLUMNS} FROM autumn_webhook_deliveries WHERE id = $1"
                    )))
                    .bind::<Text, _>(&log.id),
                )
                .get_result::<LogRow>(&mut *conn)
                .await
                .optional()?
                .map(LogRow::into_log)
                .transpose()?;
                super::log_delivery_repeats_failure(stored.as_ref(), log)
            } else {
                false
            };
            let upsert = format!("{UPSERT_LOG_SQL}{SKIP_IGNORED_SQL}");
            if write_log_on(conn, log, &upsert).await? == 0 {
                return Ok(false); // a final log, or a duplicate outcome
            }
            let failed_now = match outcome(log) {
                // A 2xx on a `Failed` subscription comes from a replay. It
                // reactivates the subscription in this transaction.
                Outcome::Success => {
                    cached(
                        diesel::sql_query(sql(REACTIVATE_SQL))
                            .bind::<Text, _>(&log.subscription_id),
                    )
                    .execute(&mut *conn)
                    .await?;
                    false
                }
                // A DLQ move of a counted failure is not a new failure.
                Outcome::Failure if counted => false,
                Outcome::Failure => {
                    let changed = cached(
                        diesel::sql_query(sql(FAILURE_SQL))
                            .bind::<Integer, _>(FAILURE_LIMIT)
                            .bind::<Text, _>(&log.subscription_id),
                    )
                    .execute(&mut *conn)
                    .await?;
                    changed > 0
                        && cached(
                            diesel::sql_query(sql(&format!(
                                "SELECT {SUBSCRIPTION_COLUMNS} FROM autumn_webhook_subscriptions \
                                 WHERE id = $1"
                            )))
                            .bind::<Text, _>(&log.subscription_id),
                        )
                        .get_result::<SubscriptionRow>(&mut *conn)
                        .await
                        .optional()?
                        .is_some_and(|row| row.status == "failed")
                }
                Outcome::Pending => false,
            };
            Ok::<_, AutumnError>(failed_now)
        }
        .scope_boxed()
    })
    .await
}

type StoreFuture<T> = Pin<Box<dyn Future<Output = AutumnResult<T>> + Send>>;

impl OutboundWebhookHandler for SqlOutboundWebhookStore {
    fn get_subscriptions(&self, topic: &str) -> StoreFuture<Vec<WebhookSubscription>> {
        let store = self.clone();
        let topic = topic.to_owned();
        Box::pin(async move {
            let mut conn = store.conn().await?;
            // On Postgres the topic is matched in SQL, so a dispatch reads the topic's
            // subscriptions and not every active one. The Rust check below stays the
            // authority; the SQL only narrows. A row whose JSON holds `\u0000` is
            // returned for every topic, because Postgres `jsonb` cannot hold that
            // character and the cast would fail the read. A topic with a NUL byte
            // cannot be bound as Postgres text, so it reads every active row.
            let rows = crate::backend_select! {
                pg => {
                    if topic.contains('\0') {
                        load_active_subscriptions(&mut conn).await?
                    } else {
                        cached(
                            diesel::sql_query(format!(
                                "SELECT {SUBSCRIPTION_COLUMNS} FROM autumn_webhook_subscriptions \
                                 WHERE CASE WHEN strpos(event_topics, E'\\\\u0000') > 0 THEN TRUE \
                                   ELSE event_topics::jsonb @> jsonb_build_array($1::text) END \
                                 AND status = 'active' ORDER BY id"
                            ))
                            .bind::<Text, _>(&topic),
                        )
                        .load::<SubscriptionRow>(&mut conn)
                        .await
                        .map_err(|error| db_error("subscription read", &error))?
                    }
                },
                sqlite => { load_active_subscriptions(&mut conn).await? },
            };
            let mut subs = Vec::new();
            for row in rows {
                let sub = row.into_subscription()?;
                if sub.event_topics.contains(&topic) {
                    subs.push(sub);
                }
            }
            Ok(subs)
        })
    }

    fn log_delivery(&self, log: WebhookDeliveryLog) -> StoreFuture<()> {
        let store = self.clone();
        Box::pin(async move {
            let mut conn = store.conn().await?;
            if log_with_outcome(&mut conn, &log).await? {
                tracing::warn!(
                    subscription_id = %log.subscription_id,
                    "Webhook subscription auto-disabled due to 50 consecutive failures"
                );
            }
            Ok(())
        })
    }

    fn replace_delivery_log(&self, log: WebhookDeliveryLog) -> StoreFuture<()> {
        let store = self.clone();
        Box::pin(async move { store.write_log(&log).await })
    }

    fn get_subscription(
        &self,
        id: &WebhookSubscriptionId,
    ) -> StoreFuture<Option<WebhookSubscription>> {
        let store = self.clone();
        let id = id.to_owned();
        Box::pin(async move { store.subscription(&id).await })
    }

    fn get_dlq_logs(&self) -> StoreFuture<Vec<WebhookDeliveryLog>> {
        let store = self.clone();
        Box::pin(async move {
            store
                .load_logs(
                    &format!(
                        "SELECT {LOG_COLUMNS} FROM autumn_webhook_deliveries \
                         WHERE is_dlq ORDER BY logged_at DESC LIMIT $1"
                    ),
                    DLQ_READ_LIMIT,
                )
                .await
        })
    }

    fn get_delivery_log(&self, id: &WebhookDeliveryId) -> StoreFuture<Option<WebhookDeliveryLog>> {
        let store = self.clone();
        let id = id.to_owned();
        Box::pin(async move {
            cached(
                diesel::sql_query(sql(&format!(
                    "SELECT {LOG_COLUMNS} FROM autumn_webhook_deliveries WHERE id = $1"
                )))
                .bind::<Text, _>(&id),
            )
            .get_result::<LogRow>(&mut store.conn().await?)
            .await
            .optional()
            .map_err(|error| db_error("log read", &error))?
            .map(LogRow::into_log)
            .transpose()
        })
    }

    #[allow(
        clippy::type_complexity,
        reason = "the boxed-future shape every method of the trait spells out"
    )]
    fn get_delivery_logs_by_id<'a>(
        &'a self,
        ids: &'a [WebhookDeliveryId],
    ) -> Pin<
        Box<
            dyn Future<Output = AutumnResult<HashMap<WebhookDeliveryId, WebhookDeliveryLog>>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let mut logs = HashMap::new();
            if ids.is_empty() {
                return Ok(logs);
            }
            // Postgres reads the logs in one `= ANY($1)` statement per chunk.
            // SQLite reads them one by one: it has no array bind, and an
            // in-process read costs no round trip.
            crate::backend_select! {
                pg => {
                    let mut conn = self.conn().await?;
                    for chunk in ids.chunks(LOG_READ_CHUNK) {
                        let keys: Vec<&str> = chunk.iter().map(WebhookDeliveryId::as_str).collect();
                        let rows = cached(
                            diesel::sql_query(format!(
                                "SELECT {LOG_COLUMNS} FROM autumn_webhook_deliveries \
                                 WHERE id = ANY($1)"
                            ))
                            .bind::<diesel::sql_types::Array<Text>, _>(keys),
                        )
                        .load::<LogRow>(&mut conn)
                        .await
                        .map_err(|error| db_error("log read", &error))?;
                        for row in rows {
                            let log = row.into_log()?;
                            logs.insert(log.id.clone(), log);
                        }
                    }
                },
                sqlite => {
                    for id in ids {
                        if let Some(log) = self.get_delivery_log(id).await? {
                            logs.insert(id.clone(), log);
                        }
                    }
                },
            }
            Ok(logs)
        })
    }

    fn reset_subscription_failures(&self, id: &WebhookSubscriptionId) -> StoreFuture<()> {
        let store = self.clone();
        let id = id.to_owned();
        Box::pin(async move { store.update_subscription(RESET_FAILURES_SQL, &id).await })
    }

    fn reactivate_failed_subscription(&self, id: &WebhookSubscriptionId) -> StoreFuture<()> {
        let store = self.clone();
        let id = id.to_owned();
        Box::pin(async move { store.update_subscription(REACTIVATE_SQL, &id).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(status: Option<u16>, error: Option<&str>) -> WebhookDeliveryLog {
        WebhookDeliveryLog {
            id: "l".into(),
            subscription_id: "s".into(),
            topic: "t".to_owned(),
            payload: "{}".to_owned(),
            request_headers: HashMap::new(),
            response_status: status,
            response_body: None,
            elapsed_ms: 0,
            attempt: 1,
            max_attempts: 5,
            is_dlq: false,
            last_error: error.map(str::to_owned),
            timestamp: Timestamp::MIN,
        }
    }

    #[test]
    fn outcome_matches_the_in_memory_store() {
        assert_eq!(outcome(&log(Some(204), None)), Outcome::Success);
        assert_eq!(outcome(&log(Some(500), Some("500"))), Outcome::Failure);
        assert_eq!(outcome(&log(Some(302), None)), Outcome::Failure);
        assert_eq!(outcome(&log(None, Some("timeout"))), Outcome::Failure);
        assert_eq!(outcome(&log(None, None)), Outcome::Pending);
    }

    #[test]
    fn only_a_failure_reads_the_stored_log() {
        assert!(!reads_stored_log(&log(Some(200), None)));
        assert!(!reads_stored_log(&log(Some(204), None)));
        assert!(!reads_stored_log(&log(None, None)));
        assert!(reads_stored_log(&log(Some(500), Some("500"))));
        assert!(reads_stored_log(&log(Some(302), None)));
        assert!(reads_stored_log(&log(None, Some("timeout"))));
    }

    /// The read is skipped only where its answer is not used: for a success
    /// or a pending log, `counted` is never consulted, and
    /// `log_delivery_repeats_failure` is `false` for any success.
    #[test]
    fn a_skipped_read_cannot_change_the_outcome() {
        let stored_variants = [
            None,
            Some(log(None, None)),
            Some(log(Some(200), None)),
            Some(log(Some(500), Some("500"))),
            Some(log(None, Some("timeout"))),
        ];
        for stored in &stored_variants {
            let success = log(Some(200), None);
            assert!(!super::super::log_delivery_repeats_failure(
                stored.as_ref(),
                &success
            ));
        }
        for new in [log(Some(200), None), log(None, None)] {
            assert_ne!(outcome(&new), Outcome::Failure);
            assert!(!reads_stored_log(&new));
        }
    }

    #[test]
    fn status_round_trips() {
        for status in [
            WebhookSubscriptionStatus::Active,
            WebhookSubscriptionStatus::Disabled,
            WebhookSubscriptionStatus::Failed,
        ] {
            assert_eq!(parse_status(status.as_str()).unwrap(), status);
        }
        assert!(parse_status("paused").is_err());
    }
}
