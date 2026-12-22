//! Database-backed [`BillingStore`] over `autumn_web::RuntimeConnection`.
//!
//! Backend-portable diesel only (`Text`, `BigInt`, `Timestamp`); no
//! Postgres-only SQL, so the Postgres and `SQLite` lanes both compile. The
//! matching migration is `migrations/20260910203829_billing_mirror`.
//!
//! Every guarded upsert runs select-then-write inside one
//! `scoped_immediate_transaction`. On `SQLite` it takes the write lock before
//! the read, so concurrent writers queue on `busy_timeout`. A deferred
//! transaction fails there at once: its snapshot is stale when it upgrades
//! from read to write (#4144). On Postgres it is a plain transaction. The
//! ledger claim and the dunning claim are single conditional statements, so
//! two processes never both win.

use std::time::Duration;

use autumn_web::RuntimeConnection;
use autumn_web::db::{SqlDateTime, scoped_immediate_transaction};
use autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
use autumn_web::time::{SignedDuration, Timestamp, tz};
use diesel::prelude::*;
use diesel::result::{DatabaseErrorKind, Error as DieselError};
use diesel_async::RunQueryDsl;
use diesel_async::pooled_connection::deadpool::Pool;

use super::{
    BillingStore, CustomerUpsert, EventClaim, Guard, InvoiceUpsert, StoreFuture,
    SubscriptionUpsert, Write, guard, guard_subscription,
};
use crate::error::BillingError;
use crate::model::{
    Customer, CustomerId, DunningAttempt, DunningState, Invoice, InvoiceId, InvoiceStatus,
    ProviderId, Subscription, SubscriptionId, SubscriptionStatus,
};
use crate::money::{Currency, Money, MoneyError};
use crate::plan::PlanId;

// ── Schema ──────────────────────────────────────────────────────────────
//
// Mirrors `migrations/20260910203829_billing_mirror/up.sql`. Booleans are
// `BigInt` 0/1 and timestamps are `Timestamp` (UTC, no zone) so both lanes
// share one schema.

diesel::table! {
    billing_customers (id) {
        id -> Text,
        user_id -> Nullable<Text>,
        provider -> Text,
        provider_customer_id -> Text,
        email -> Nullable<Text>,
        created_at -> Timestamp,
        updated_at -> Timestamp,
    }
}

diesel::table! {
    billing_subscriptions (id) {
        id -> Text,
        customer_id -> Text,
        provider_subscription_id -> Text,
        provider_price_id -> Nullable<Text>,
        plan_id -> Nullable<Text>,
        status -> Text,
        quantity -> BigInt,
        current_period_end -> Nullable<Timestamp>,
        cancel_at_period_end -> BigInt,
        last_event_at -> Timestamp,
        created_at -> Timestamp,
        updated_at -> Timestamp,
    }
}

diesel::table! {
    billing_invoices (id) {
        id -> Text,
        customer_id -> Text,
        subscription_id -> Nullable<Text>,
        provider_invoice_id -> Text,
        status -> Text,
        amount_due_minor -> BigInt,
        amount_paid_minor -> BigInt,
        currency -> Text,
        attempt_count -> BigInt,
        next_payment_attempt -> Nullable<Timestamp>,
        last_event_at -> Timestamp,
        created_at -> Timestamp,
        updated_at -> Timestamp,
        provider_subscription_id -> Nullable<Text>,
    }
}

diesel::table! {
    billing_events (provider_event_id) {
        provider_event_id -> Text,
        kind -> Text,
        claimed_at -> Timestamp,
        applied_at -> Nullable<Timestamp>,
    }
}

diesel::table! {
    billing_dunning (invoice_id) {
        invoice_id -> Text,
        customer_id -> Text,
        subscription_id -> Nullable<Text>,
        attempt -> BigInt,
        next_attempt_at -> Timestamp,
        state -> Text,
        updated_at -> Timestamp,
    }
}

// ── Rows ────────────────────────────────────────────────────────────────

#[derive(Debug, Queryable, Selectable, Insertable, AsChangeset)]
#[diesel(table_name = billing_customers)]
#[diesel(treat_none_as_null = true)]
struct CustomerRow {
    id: String,
    user_id: Option<String>,
    provider: String,
    provider_customer_id: String,
    email: Option<String>,
    created_at: SqlDateTime,
    updated_at: SqlDateTime,
}

#[derive(Debug, Queryable, Selectable, Insertable, AsChangeset)]
#[diesel(table_name = billing_subscriptions)]
#[diesel(treat_none_as_null = true)]
struct SubscriptionRow {
    id: String,
    customer_id: String,
    provider_subscription_id: String,
    provider_price_id: Option<String>,
    plan_id: Option<String>,
    status: String,
    quantity: i64,
    current_period_end: Option<SqlDateTime>,
    cancel_at_period_end: i64,
    last_event_at: SqlDateTime,
    created_at: SqlDateTime,
    updated_at: SqlDateTime,
}

#[derive(Debug, Queryable, Selectable, Insertable, AsChangeset)]
#[diesel(table_name = billing_invoices)]
#[diesel(treat_none_as_null = true)]
struct InvoiceRow {
    id: String,
    customer_id: String,
    subscription_id: Option<String>,
    provider_invoice_id: String,
    status: String,
    amount_due_minor: i64,
    amount_paid_minor: i64,
    currency: String,
    attempt_count: i64,
    next_payment_attempt: Option<SqlDateTime>,
    last_event_at: SqlDateTime,
    created_at: SqlDateTime,
    updated_at: SqlDateTime,
    // Keep last. The migration appends this column, and `Queryable` reads by position.
    provider_subscription_id: Option<String>,
}

#[derive(Debug, Queryable, Selectable, Insertable, AsChangeset)]
#[diesel(table_name = billing_events)]
#[diesel(treat_none_as_null = true)]
struct EventRow {
    provider_event_id: String,
    kind: String,
    claimed_at: SqlDateTime,
    applied_at: Option<SqlDateTime>,
}

#[derive(Debug, Queryable, Selectable, Insertable, AsChangeset)]
#[diesel(table_name = billing_dunning)]
#[diesel(treat_none_as_null = true)]
struct DunningRow {
    invoice_id: String,
    customer_id: String,
    subscription_id: Option<String>,
    attempt: i64,
    next_attempt_at: SqlDateTime,
    state: String,
    updated_at: SqlDateTime,
}

// ── Conversions ─────────────────────────────────────────────────────────

/// An instant as the UTC wall-clock value the `Timestamp` columns hold.
fn to_naive(at: Timestamp) -> SqlDateTime {
    SqlDateTime(tz::Offset::UTC.to_datetime(at))
}

/// A stored UTC wall-clock value as an instant. A value past either end of
/// [`Timestamp`]'s range saturates to [`Timestamp::MAX`] / [`Timestamp::MIN`].
fn to_utc(at: SqlDateTime) -> Timestamp {
    tz::Offset::UTC.to_timestamp(at.0).unwrap_or_else(|_| {
        if at.0.year() < 0 {
            Timestamp::MIN
        } else {
            Timestamp::MAX
        }
    })
}

const fn bool_to_int(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

fn bad_stored(kind: &str, value: &str) -> BillingError {
    BillingError::store(format!("stored {kind} {value:?} is not valid"))
}

impl CustomerRow {
    fn into_model(self) -> Customer {
        Customer {
            id: self.id.into(),
            user_id: self.user_id,
            provider: self.provider,
            provider_customer_id: ProviderId::new(self.provider_customer_id),
            email: self.email,
            created_at: to_utc(self.created_at),
            updated_at: to_utc(self.updated_at),
        }
    }
}

impl SubscriptionRow {
    fn from_upsert(id: String, created_at: Timestamp, upsert: SubscriptionUpsert) -> Self {
        Self {
            id,
            customer_id: upsert.customer_id.into(),
            provider_subscription_id: upsert.provider_subscription_id.as_str().to_owned(),
            provider_price_id: upsert.provider_price_id.map(|p| p.as_str().to_owned()),
            plan_id: upsert.plan_id.map(|p| p.as_str().to_owned()),
            status: upsert.status.as_str().to_owned(),
            quantity: upsert.quantity,
            current_period_end: upsert.current_period_end.map(to_naive),
            cancel_at_period_end: bool_to_int(upsert.cancel_at_period_end),
            last_event_at: to_naive(upsert.occurred_at),
            created_at: to_naive(created_at),
            updated_at: to_naive(upsert.now),
        }
    }

    fn into_model(self) -> Result<Subscription, BillingError> {
        let status = SubscriptionStatus::parse(&self.status)
            .ok_or_else(|| bad_stored("subscription status", &self.status))?;
        Ok(Subscription {
            id: self.id.into(),
            customer_id: self.customer_id.into(),
            provider_subscription_id: ProviderId::new(self.provider_subscription_id),
            provider_price_id: self.provider_price_id.map(ProviderId::new),
            plan_id: self.plan_id.map(PlanId::new),
            status,
            quantity: self.quantity,
            current_period_end: self.current_period_end.map(to_utc),
            cancel_at_period_end: self.cancel_at_period_end != 0,
            last_event_at: to_utc(self.last_event_at),
            created_at: to_utc(self.created_at),
            updated_at: to_utc(self.updated_at),
        })
    }
}

impl InvoiceRow {
    fn from_upsert(
        id: String,
        created_at: Timestamp,
        subscription_id: Option<String>,
        provider_subscription_id: Option<String>,
        upsert: InvoiceUpsert,
    ) -> Result<Self, BillingError> {
        let currency = upsert.amount_due.currency();
        if upsert.amount_paid.currency() != currency {
            return Err(
                MoneyError::CurrencyMismatch(currency, upsert.amount_paid.currency()).into(),
            );
        }
        Ok(Self {
            id,
            customer_id: upsert.customer_id.into(),
            subscription_id,
            provider_invoice_id: upsert.provider_invoice_id.as_str().to_owned(),
            status: upsert.status.as_str().to_owned(),
            amount_due_minor: upsert.amount_due.minor(),
            amount_paid_minor: upsert.amount_paid.minor(),
            currency: currency.code().to_owned(),
            attempt_count: upsert.attempt_count,
            next_payment_attempt: upsert.next_payment_attempt.map(to_naive),
            last_event_at: to_naive(upsert.occurred_at),
            created_at: to_naive(created_at),
            updated_at: to_naive(upsert.now),
            provider_subscription_id,
        })
    }

    fn into_model(self) -> Result<Invoice, BillingError> {
        let status = InvoiceStatus::parse(&self.status)
            .ok_or_else(|| bad_stored("invoice status", &self.status))?;
        let currency = Currency::new(&self.currency)?;
        Ok(Invoice {
            id: self.id.into(),
            customer_id: self.customer_id.into(),
            subscription_id: self.subscription_id.map(Into::into),
            provider_subscription_id: self.provider_subscription_id.map(ProviderId::new),
            provider_invoice_id: ProviderId::new(self.provider_invoice_id),
            status,
            amount_due: Money::from_minor(self.amount_due_minor, currency),
            amount_paid: Money::from_minor(self.amount_paid_minor, currency),
            attempt_count: self.attempt_count,
            next_payment_attempt: self.next_payment_attempt.map(to_utc),
            last_event_at: to_utc(self.last_event_at),
            created_at: to_utc(self.created_at),
            updated_at: to_utc(self.updated_at),
        })
    }
}

impl DunningRow {
    fn from_model(attempt: DunningAttempt) -> Self {
        Self {
            invoice_id: attempt.invoice_id.into(),
            customer_id: attempt.customer_id.into(),
            subscription_id: attempt.subscription_id.map(Into::into),
            attempt: attempt.attempt,
            next_attempt_at: to_naive(attempt.next_attempt_at),
            state: attempt.state.as_str().to_owned(),
            updated_at: to_naive(attempt.updated_at),
        }
    }

    fn into_model(self) -> Result<DunningAttempt, BillingError> {
        let state = DunningState::parse(&self.state)
            .ok_or_else(|| bad_stored("dunning state", &self.state))?;
        Ok(DunningAttempt {
            invoice_id: self.invoice_id.into(),
            customer_id: self.customer_id.into(),
            subscription_id: self.subscription_id.map(Into::into),
            attempt: self.attempt,
            next_attempt_at: to_utc(self.next_attempt_at),
            state,
            updated_at: to_utc(self.updated_at),
        })
    }
}

// ── Errors ──────────────────────────────────────────────────────────────

/// Error inside a transaction closure: diesel's own, or a billing error
/// raised while decoding a row. `scoped_immediate_transaction` needs
/// `From<diesel::result::Error>`, which [`BillingError`] does not implement.
#[derive(Debug)]
enum TxError {
    Db(DieselError),
    Billing(BillingError),
}

impl From<DieselError> for TxError {
    fn from(err: DieselError) -> Self {
        Self::Db(err)
    }
}

impl From<BillingError> for TxError {
    fn from(err: BillingError) -> Self {
        Self::Billing(err)
    }
}

impl TxError {
    /// Map to a [`BillingError`]; `op` names the store operation.
    fn into_billing(self, op: &'static str) -> BillingError {
        match self {
            Self::Db(err) => db_err(op, &err),
            Self::Billing(err) => err,
        }
    }
}

/// Map a database error to a `Store` error. The error message names the
/// operation only. The raw driver error (which can carry key values) goes to
/// the `debug` log.
fn db_err(op: &'static str, err: &dyn std::fmt::Display) -> BillingError {
    tracing::debug!(op, error = %err, "🍂 Autumn Billing: mirror store query failed");
    BillingError::store(format!("database query failed: {op}"))
}

const fn is_unique_violation(err: &DieselError) -> bool {
    matches!(
        err,
        DieselError::DatabaseError(DatabaseErrorKind::UniqueViolation, _)
    )
}

// ── Store ───────────────────────────────────────────────────────────────

/// Database mirror store.
pub struct DbBillingStore {
    pool: Pool<RuntimeConnection>,
}

impl std::fmt::Debug for DbBillingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbBillingStore").finish_non_exhaustive()
    }
}

type PooledConn = diesel_async::pooled_connection::deadpool::Object<RuntimeConnection>;

impl DbBillingStore {
    /// Build over the app's primary pool.
    #[must_use]
    pub const fn new(pool: Pool<RuntimeConnection>) -> Self {
        Self { pool }
    }

    async fn conn(&self) -> Result<PooledConn, BillingError> {
        self.pool
            .get()
            .await
            .map_err(|err| db_err("acquire connection", &err))
    }
}

impl DbBillingStore {
    /// The row that made a customer insert or link fail its unique key: the
    /// user's row, else the row of the provider customer.
    async fn mirrored_customer(
        &self,
        user_id: Option<&str>,
        provider_customer_id: &ProviderId,
    ) -> Result<Option<Customer>, BillingError> {
        if let Some(user_id) = user_id
            && let Some(row) = self.customer_by_user(user_id).await?
        {
            return Ok(Some(row));
        }
        self.customer_by_provider_id(provider_customer_id).await
    }
}

/// The cutoff before which a `processing` claim counts as abandoned.
fn stale_cutoff(now: Timestamp, stale_after: Duration) -> Option<SqlDateTime> {
    SignedDuration::try_from(stale_after)
        .ok()
        .and_then(|d| now.checked_sub(d).ok())
        .map(to_naive)
}

/// Tries before `upsert_subscription` gives up on concurrent writers.
const SUBSCRIPTION_WRITE_ATTEMPTS: usize = 8;

impl DbBillingStore {
    /// One guarded subscription write. `None` means a concurrent writer won
    /// the row between the read and the write, so the caller reads again.
    ///
    /// The write is a compare-and-set on the row it read, and an insert
    /// that loses the unique key. The guard and the tie check always run
    /// against the row that is in the database at write time.
    async fn try_upsert_subscription(
        &self,
        upsert: SubscriptionUpsert,
    ) -> Result<Option<Write<SubscriptionRow>>, BillingError> {
        let mut conn = self.conn().await?;
        let result = scoped_immediate_transaction::<Option<Write<SubscriptionRow>>, TxError, _>(
            &mut conn,
            move |conn| {
                async move {
                    let existing: Option<SubscriptionRow> = billing_subscriptions::table
                        .filter(
                            billing_subscriptions::provider_subscription_id
                                .eq(upsert.provider_subscription_id.as_str()),
                        )
                        .select(SubscriptionRow::as_select())
                        .first(conn)
                        .await
                        .optional()?;
                    let Some(current) = existing else {
                        let row = SubscriptionRow::from_upsert(
                            upsert.new_id.as_str().to_owned(),
                            upsert.now,
                            upsert,
                        );
                        diesel::insert_into(billing_subscriptions::table)
                            .values(&row)
                            .execute(conn)
                            .await?;
                        return Ok(Some(Write::Applied(row)));
                    };
                    let current_status = SubscriptionStatus::parse(&current.status)
                        .ok_or_else(|| bad_stored("subscription status", &current.status))?;
                    match guard_subscription(to_utc(current.last_event_at), current_status, &upsert)
                    {
                        Guard::Apply => {}
                        Guard::Unchanged => return Ok(Some(Write::Unchanged(current))),
                        Guard::Stale => return Ok(Some(Write::Stale(current))),
                        Guard::Tie => return Ok(Some(Write::Tie(current))),
                    }
                    let mut row = SubscriptionRow::from_upsert(
                        current.id.clone(),
                        to_utc(current.created_at),
                        upsert,
                    );
                    // A snapshot without these fields keeps the stored values.
                    row.provider_price_id = row.provider_price_id.or(current.provider_price_id);
                    row.plan_id = row.plan_id.or(current.plan_id);
                    row.current_period_end = row.current_period_end.or(current.current_period_end);
                    let changed = diesel::update(
                        billing_subscriptions::table
                            .find(&row.id)
                            .filter(billing_subscriptions::status.eq(&current.status))
                            .filter(billing_subscriptions::last_event_at.eq(current.last_event_at))
                            .filter(billing_subscriptions::updated_at.eq(current.updated_at)),
                    )
                    .set(&row)
                    .execute(conn)
                    .await?;
                    Ok((changed == 1).then_some(Write::Applied(row)))
                }
                .scope_boxed()
            },
        )
        .await;
        match result {
            // The insert lost the unique key to a concurrent writer.
            Err(TxError::Db(err)) if is_unique_violation(&err) => Ok(None),
            other => other.map_err(|err| err.into_billing("upsert_subscription")),
        }
    }
}

impl BillingStore for DbBillingStore {
    fn claim_event<'a>(
        &'a self,
        event_id: &'a str,
        kind: &'a str,
        now: Timestamp,
        stale_after: Duration,
    ) -> StoreFuture<'a, EventClaim> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let existing: Option<Option<SqlDateTime>> = billing_events::table
                .find(event_id)
                .select(billing_events::applied_at)
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("claim_event", &err))?;
            match existing {
                // First delivery: insert-if-absent. A concurrent insert of the
                // same id loses on the primary key and is a duplicate.
                None => {
                    let row = EventRow {
                        provider_event_id: event_id.to_owned(),
                        kind: kind.to_owned(),
                        claimed_at: to_naive(now),
                        applied_at: None,
                    };
                    match diesel::insert_into(billing_events::table)
                        .values(&row)
                        .execute(&mut conn)
                        .await
                    {
                        Ok(_) => Ok(EventClaim::Claimed),
                        // Another delivery inserted first. It may still fail.
                        // If it already finished, the retry gets `Applied`.
                        Err(err) if is_unique_violation(&err) => Ok(EventClaim::InFlight),
                        Err(err) => Err(db_err("claim_event", &err)),
                    }
                }
                Some(Some(_)) => Ok(EventClaim::Applied),
                // In flight: re-claim only when the claim is stale. One
                // conditional update, so two re-claimers cannot both win.
                Some(None) => {
                    let Some(cutoff) = stale_cutoff(now, stale_after) else {
                        return Ok(EventClaim::InFlight);
                    };
                    let updated = diesel::update(
                        billing_events::table.filter(
                            billing_events::provider_event_id
                                .eq(event_id)
                                .and(billing_events::applied_at.is_null())
                                .and(billing_events::claimed_at.le(cutoff)),
                        ),
                    )
                    .set(billing_events::claimed_at.eq(to_naive(now)))
                    .execute(&mut conn)
                    .await
                    .map_err(|err| db_err("claim_event", &err))?;
                    Ok(if updated == 1 {
                        EventClaim::Claimed
                    } else {
                        EventClaim::InFlight
                    })
                }
            }
        })
    }

    fn finish_event<'a>(&'a self, event_id: &'a str, now: Timestamp) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            diesel::update(billing_events::table.find(event_id))
                .set(billing_events::applied_at.eq(Some(to_naive(now))))
                .execute(&mut conn)
                .await
                .map_err(|err| db_err("finish_event", &err))?;
            Ok(())
        })
    }

    fn release_event<'a>(&'a self, event_id: &'a str) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            diesel::delete(
                billing_events::table.filter(
                    billing_events::provider_event_id
                        .eq(event_id)
                        .and(billing_events::applied_at.is_null()),
                ),
            )
            .execute(&mut conn)
            .await
            .map_err(|err| db_err("release_event", &err))?;
            Ok(())
        })
    }

    fn applied_event_count(&self) -> StoreFuture<'_, u64> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let count: i64 = billing_events::table
                .filter(billing_events::applied_at.is_not_null())
                .count()
                .get_result(&mut conn)
                .await
                .map_err(|err| db_err("applied_event_count", &err))?;
            Ok(u64::try_from(count).unwrap_or(0))
        })
    }

    fn upsert_customer(&self, upsert: CustomerUpsert) -> StoreFuture<'_, Customer> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let user_id = upsert.user_id.clone();
            let provider_customer_id = upsert.provider_customer_id.clone();
            let result =
                scoped_immediate_transaction::<CustomerRow, TxError, _>(&mut conn, move |conn| {
                    async move {
                        let existing: Option<CustomerRow> = billing_customers::table
                            .filter(
                                billing_customers::provider_customer_id
                                    .eq(upsert.provider_customer_id.as_str()),
                            )
                            .select(CustomerRow::as_select())
                            .first(conn)
                            .await
                            .optional()?;
                        let Some(current) = existing else {
                            let row = CustomerRow {
                                id: upsert.new_id.into(),
                                user_id: upsert.user_id,
                                provider: upsert.provider,
                                provider_customer_id: upsert
                                    .provider_customer_id
                                    .as_str()
                                    .to_owned(),
                                email: upsert.email,
                                created_at: to_naive(upsert.now),
                                updated_at: to_naive(upsert.now),
                            };
                            diesel::insert_into(billing_customers::table)
                                .values(&row)
                                .execute(conn)
                                .await?;
                            return Ok(row);
                        };
                        // A link is set once; an email is replaced. Two scoped
                        // UPDATEs, never a whole-row `.set(&current)`: `current`
                        // is a snapshot read a moment earlier, and every billing
                        // webhook reaches this upsert (even with nothing of its
                        // own to change) — writing `current.user_id` back
                        // unconditionally would silently undo a concurrent
                        // `BillingStore::relink_customer` landing between this
                        // read and this write, reverting an operator's migration
                        // mid-flight. The `user_id IS NULL` filter is evaluated
                        // by the database against the row's current state at
                        // UPDATE time, not this snapshot, so it can only ever
                        // link a row that is still actually unlinked; the email/
                        // timestamp update never touches the `user_id` column at
                        // all, so it can never be the write that reverts a
                        // relink either.
                        if let Some(new_user_id) = &upsert.user_id {
                            diesel::update(
                                billing_customers::table
                                    .filter(billing_customers::id.eq(&current.id))
                                    .filter(billing_customers::user_id.is_null()),
                            )
                            .set(billing_customers::user_id.eq(new_user_id))
                            .execute(conn)
                            .await?;
                        }
                        match &upsert.email {
                            Some(email) => {
                                diesel::update(
                                    billing_customers::table
                                        .filter(billing_customers::id.eq(&current.id)),
                                )
                                .set((
                                    billing_customers::email.eq(email),
                                    billing_customers::updated_at.eq(to_naive(upsert.now)),
                                ))
                                .execute(conn)
                                .await?;
                            }
                            None => {
                                diesel::update(
                                    billing_customers::table
                                        .filter(billing_customers::id.eq(&current.id)),
                                )
                                .set(billing_customers::updated_at.eq(to_naive(upsert.now)))
                                .execute(conn)
                                .await?;
                            }
                        }
                        let final_row: CustomerRow = billing_customers::table
                            .filter(billing_customers::id.eq(&current.id))
                            .select(CustomerRow::as_select())
                            .first(conn)
                            .await?;
                        Ok(final_row)
                    }
                    .scope_boxed()
                })
                .await;
            match result {
                Ok(row) => Ok(row.into_model()),
                // A concurrent call linked the same user (partial unique index
                // on `user_id`) or mirrored the same provider customer. That
                // row is the customer; the extra provider customer is an orphan.
                Err(TxError::Db(err)) if is_unique_violation(&err) => {
                    // The lookup takes its own connection. Callers that each
                    // held one here could empty the pool and wait for each
                    // other.
                    drop(conn);
                    let row = self
                        .mirrored_customer(user_id.as_deref(), &provider_customer_id)
                        .await?;
                    let Some(row) = row else {
                        return Err(db_err("upsert_customer", &err));
                    };
                    tracing::info!(
                        customer_id = %row.id,
                        provider_customer_id = %provider_customer_id,
                        "🍂 Autumn Billing: customer already mirrored by a concurrent call; existing row kept"
                    );
                    Ok(row)
                }
                Err(err) => Err(err.into_billing("upsert_customer")),
            }
        })
    }

    fn customer_by_id<'a>(&'a self, id: &'a CustomerId) -> StoreFuture<'a, Option<Customer>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<CustomerRow> = billing_customers::table
                .find(id)
                .select(CustomerRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("customer_by_id", &err))?;
            Ok(row.map(CustomerRow::into_model))
        })
    }

    fn customer_by_user<'a>(&'a self, user_id: &'a str) -> StoreFuture<'a, Option<Customer>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<CustomerRow> = billing_customers::table
                .filter(billing_customers::user_id.eq(user_id))
                .order(billing_customers::created_at.asc())
                .select(CustomerRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("customer_by_user", &err))?;
            Ok(row.map(CustomerRow::into_model))
        })
    }

    fn customer_by_provider_id<'a>(
        &'a self,
        provider_customer_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Customer>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<CustomerRow> = billing_customers::table
                .filter(billing_customers::provider_customer_id.eq(provider_customer_id.as_str()))
                .select(CustomerRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("customer_by_provider_id", &err))?;
            Ok(row.map(CustomerRow::into_model))
        })
    }

    fn relink_customer<'a>(
        &'a self,
        id: &'a CustomerId,
        user_id: String,
        now: Timestamp,
    ) -> StoreFuture<'a, Option<Customer>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let result = scoped_immediate_transaction::<Option<CustomerRow>, TxError, _>(
                &mut conn,
                move |conn| {
                    async move {
                        let existing: Option<CustomerRow> = billing_customers::table
                            .find(id)
                            .select(CustomerRow::as_select())
                            .first(conn)
                            .await
                            .optional()?;
                        let Some(current) = existing else {
                            return Ok(None);
                        };
                        // Column-scoped, symmetric to `upsert_customer`'s fix
                        // above: a whole-row `.set(&current)` here would write
                        // back this snapshot's `email` too, silently erasing a
                        // concurrent webhook's `upsert_customer` email refresh
                        // landing in the window between this read and this
                        // write. Touch only the two columns this operation
                        // actually intends to change.
                        diesel::update(billing_customers::table.find(&current.id))
                            .set((
                                billing_customers::user_id.eq(&user_id),
                                billing_customers::updated_at.eq(to_naive(now)),
                            ))
                            .execute(conn)
                            .await?;
                        let final_row: CustomerRow = billing_customers::table
                            .find(&current.id)
                            .select(CustomerRow::as_select())
                            .first(conn)
                            .await?;
                        Ok(Some(final_row))
                    }
                    .scope_boxed()
                },
            )
            .await;
            match result {
                Ok(row) => Ok(row.map(CustomerRow::into_model)),
                Err(TxError::Db(err)) if is_unique_violation(&err) => {
                    Err(BillingError::Conflict(format!("relink_customer: {err}")))
                }
                Err(err) => Err(err.into_billing("relink_customer")),
            }
        })
    }

    fn upsert_subscription(
        &self,
        upsert: SubscriptionUpsert,
    ) -> StoreFuture<'_, Write<Subscription>> {
        Box::pin(async move {
            for _ in 0..SUBSCRIPTION_WRITE_ATTEMPTS {
                if let Some(write) = self.try_upsert_subscription(upsert.clone()).await? {
                    return write.try_map(SubscriptionRow::into_model);
                }
            }
            Err(BillingError::store(
                "upsert_subscription: too many concurrent writers",
            ))
        })
    }

    fn subscription_by_id<'a>(
        &'a self,
        id: &'a SubscriptionId,
    ) -> StoreFuture<'a, Option<Subscription>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<SubscriptionRow> = billing_subscriptions::table
                .find(id)
                .select(SubscriptionRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("subscription_by_id", &err))?;
            row.map(SubscriptionRow::into_model).transpose()
        })
    }

    fn subscription_by_provider_id<'a>(
        &'a self,
        provider_subscription_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Subscription>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<SubscriptionRow> = billing_subscriptions::table
                .filter(
                    billing_subscriptions::provider_subscription_id
                        .eq(provider_subscription_id.as_str()),
                )
                .select(SubscriptionRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("subscription_by_provider_id", &err))?;
            row.map(SubscriptionRow::into_model).transpose()
        })
    }

    fn subscriptions_for_customer<'a>(
        &'a self,
        customer_id: &'a CustomerId,
    ) -> StoreFuture<'a, Vec<Subscription>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let rows: Vec<SubscriptionRow> = billing_subscriptions::table
                .filter(billing_subscriptions::customer_id.eq(customer_id))
                .order((
                    billing_subscriptions::last_event_at.desc(),
                    billing_subscriptions::id.asc(),
                ))
                .select(SubscriptionRow::as_select())
                .load(&mut conn)
                .await
                .map_err(|err| db_err("subscriptions_for_customer", &err))?;
            rows.into_iter().map(SubscriptionRow::into_model).collect()
        })
    }

    fn set_subscription_status<'a>(
        &'a self,
        id: &'a SubscriptionId,
        status: SubscriptionStatus,
        now: Timestamp,
    ) -> StoreFuture<'a, Option<Subscription>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let updated = diesel::update(billing_subscriptions::table.find(id))
                .set((
                    billing_subscriptions::status.eq(status.as_str()),
                    billing_subscriptions::updated_at.eq(to_naive(now)),
                ))
                .execute(&mut conn)
                .await
                .map_err(|err| db_err("set_subscription_status", &err))?;
            if updated == 0 {
                return Ok(None);
            }
            let row: Option<SubscriptionRow> = billing_subscriptions::table
                .find(id)
                .select(SubscriptionRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("set_subscription_status", &err))?;
            row.map(SubscriptionRow::into_model).transpose()
        })
    }

    fn upsert_invoice(&self, upsert: InvoiceUpsert) -> StoreFuture<'_, Write<Invoice>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let write = scoped_immediate_transaction::<Write<InvoiceRow>, TxError, _>(
                &mut conn,
                move |conn| {
                    async move {
                        let existing: Option<InvoiceRow> = billing_invoices::table
                            .filter(
                                billing_invoices::provider_invoice_id
                                    .eq(upsert.provider_invoice_id.as_str()),
                            )
                            .select(InvoiceRow::as_select())
                            .first(conn)
                            .await
                            .optional()?;
                        let Some(current) = existing else {
                            let row = InvoiceRow::from_upsert(
                                upsert.new_id.as_str().to_owned(),
                                upsert.now,
                                upsert
                                    .subscription_id
                                    .as_ref()
                                    .map(|id| id.as_str().to_owned()),
                                upsert
                                    .provider_subscription_id
                                    .as_ref()
                                    .map(|id| id.as_str().to_owned()),
                                upsert,
                            )?;
                            diesel::insert_into(billing_invoices::table)
                                .values(&row)
                                .execute(conn)
                                .await?;
                            return Ok(Write::Applied(row));
                        };
                        let current_status = InvoiceStatus::parse(&current.status)
                            .ok_or_else(|| bad_stored("invoice status", &current.status))?;
                        match guard(
                            to_utc(current.last_event_at),
                            current_status.rank(),
                            false,
                            upsert.occurred_at,
                            upsert.status.rank(),
                        ) {
                            Guard::Apply => {}
                            Guard::Unchanged => return Ok(Write::Unchanged(current)),
                            Guard::Stale | Guard::Tie => return Ok(Write::Stale(current)),
                        }
                        // `None` keeps the stored link.
                        let subscription_id = upsert
                            .subscription_id
                            .clone()
                            .or_else(|| current.subscription_id.map(SubscriptionId::from));
                        let provider_subscription_id = upsert
                            .provider_subscription_id
                            .as_ref()
                            .map(|id| id.as_str().to_owned())
                            .or(current.provider_subscription_id);
                        let row = InvoiceRow::from_upsert(
                            current.id.clone(),
                            to_utc(current.created_at),
                            subscription_id.map(SubscriptionId::into_string),
                            provider_subscription_id,
                            upsert,
                        )?;
                        diesel::update(billing_invoices::table.find(&row.id))
                            .set(&row)
                            .execute(conn)
                            .await?;
                        Ok(Write::Applied(row))
                    }
                    .scope_boxed()
                },
            )
            .await
            .map_err(|err| err.into_billing("upsert_invoice"))?;
            write.try_map(InvoiceRow::into_model)
        })
    }

    fn link_subscription<'a>(
        &'a self,
        provider_subscription_id: &'a ProviderId,
        subscription_id: &'a SubscriptionId,
        now: Timestamp,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let now = to_naive(now);
            scoped_immediate_transaction::<(), TxError, _>(&mut conn, move |conn| {
                async move {
                    // Invoices already linked here are candidates too: their
                    // dunning row may have been opened after the link.
                    let candidates = billing_invoices::table
                        .filter(
                            billing_invoices::subscription_id
                                .is_null()
                                .or(billing_invoices::subscription_id.eq(subscription_id)),
                        )
                        .filter(
                            billing_invoices::provider_subscription_id
                                .eq(provider_subscription_id.as_str()),
                        );
                    let ids: Vec<String> =
                        candidates.select(billing_invoices::id).load(conn).await?;
                    if ids.is_empty() {
                        return Ok(());
                    }
                    diesel::update(
                        billing_invoices::table
                            .filter(billing_invoices::id.eq_any(&ids))
                            .filter(billing_invoices::subscription_id.is_null()),
                    )
                    .set((
                        billing_invoices::subscription_id.eq(subscription_id),
                        billing_invoices::updated_at.eq(now),
                    ))
                    .execute(conn)
                    .await?;
                    diesel::update(
                        billing_dunning::table
                            .filter(billing_dunning::invoice_id.eq_any(&ids))
                            .filter(billing_dunning::subscription_id.is_null())
                            .filter(billing_dunning::state.eq_any([
                                DunningState::Pending.as_str(),
                                DunningState::Running.as_str(),
                            ])),
                    )
                    .set((
                        billing_dunning::subscription_id.eq(subscription_id),
                        billing_dunning::updated_at.eq(now),
                    ))
                    .execute(conn)
                    .await?;
                    Ok(())
                }
                .scope_boxed()
            })
            .await
            .map_err(|err| err.into_billing("link_subscription"))
        })
    }

    fn invoice_by_id<'a>(&'a self, id: &'a InvoiceId) -> StoreFuture<'a, Option<Invoice>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<InvoiceRow> = billing_invoices::table
                .find(id)
                .select(InvoiceRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("invoice_by_id", &err))?;
            row.map(InvoiceRow::into_model).transpose()
        })
    }

    fn invoice_by_provider_id<'a>(
        &'a self,
        provider_invoice_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Invoice>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<InvoiceRow> = billing_invoices::table
                .filter(billing_invoices::provider_invoice_id.eq(provider_invoice_id.as_str()))
                .select(InvoiceRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("invoice_by_provider_id", &err))?;
            row.map(InvoiceRow::into_model).transpose()
        })
    }

    fn upsert_dunning(&self, attempt: DunningAttempt) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row = DunningRow::from_model(attempt);
            scoped_immediate_transaction::<(), TxError, _>(&mut conn, move |conn| {
                async move {
                    let updated = diesel::update(billing_dunning::table.find(&row.invoice_id))
                        .set(&row)
                        .execute(conn)
                        .await?;
                    if updated == 0 {
                        diesel::insert_into(billing_dunning::table)
                            .values(&row)
                            .execute(conn)
                            .await?;
                    }
                    Ok(())
                }
                .scope_boxed()
            })
            .await
            .map_err(|err| err.into_billing("upsert_dunning"))?;
            Ok(())
        })
    }

    fn dunning_by_invoice<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
    ) -> StoreFuture<'a, Option<DunningAttempt>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let row: Option<DunningRow> = billing_dunning::table
                .find(invoice_id)
                .select(DunningRow::as_select())
                .first(&mut conn)
                .await
                .optional()
                .map_err(|err| db_err("dunning_by_invoice", &err))?;
            row.map(DunningRow::into_model).transpose()
        })
    }

    fn claim_dunning_attempt<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
        attempt: i64,
        now: Timestamp,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            // One conditional update is the compare-and-set: only a row still
            // in `pending` at this attempt number changes, so a second caller
            // touches zero rows.
            let updated = diesel::update(
                billing_dunning::table.filter(
                    billing_dunning::invoice_id
                        .eq(invoice_id)
                        .and(billing_dunning::state.eq(DunningState::Pending.as_str()))
                        .and(billing_dunning::attempt.eq(attempt)),
                ),
            )
            .set((
                billing_dunning::state.eq(DunningState::Running.as_str()),
                billing_dunning::updated_at.eq(to_naive(now)),
            ))
            .execute(&mut conn)
            .await
            .map_err(|err| db_err("claim_dunning_attempt", &err))?;
            Ok(updated == 1)
        })
    }

    fn open_dunning(&self) -> StoreFuture<'_, Vec<DunningAttempt>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let rows: Vec<DunningRow> = billing_dunning::table
                .filter(billing_dunning::state.eq_any([
                    DunningState::Pending.as_str(),
                    DunningState::Running.as_str(),
                ]))
                .order((
                    billing_dunning::next_attempt_at.asc(),
                    billing_dunning::invoice_id.asc(),
                ))
                .select(DunningRow::as_select())
                .load(&mut conn)
                .await
                .map_err(|err| db_err("open_dunning", &err))?;
            rows.into_iter().map(DunningRow::into_model).collect()
        })
    }

    fn open_dunning_for_subscription<'a>(
        &'a self,
        subscription_id: &'a SubscriptionId,
    ) -> StoreFuture<'a, Vec<DunningAttempt>> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let rows: Vec<DunningRow> = billing_dunning::table
                .filter(billing_dunning::subscription_id.eq(subscription_id))
                .filter(billing_dunning::state.eq_any([
                    DunningState::Pending.as_str(),
                    DunningState::Running.as_str(),
                ]))
                .order((
                    billing_dunning::next_attempt_at.asc(),
                    billing_dunning::invoice_id.asc(),
                ))
                .select(DunningRow::as_select())
                .load(&mut conn)
                .await
                .map_err(|err| db_err("open_dunning_for_subscription", &err))?;
            rows.into_iter().map(DunningRow::into_model).collect()
        })
    }

    fn settle_dunning<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
        expected_attempt: i64,
        from: &'a [DunningState],
        row: DunningAttempt,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let states: Vec<&'static str> = from.iter().map(|state| state.as_str()).collect();
            let row = DunningRow::from_model(row);
            // One conditional update is the compare-and-set.
            let target = billing_dunning::table.filter(
                billing_dunning::invoice_id
                    .eq(invoice_id)
                    .and(billing_dunning::state.eq_any(states))
                    .and(billing_dunning::attempt.eq(expected_attempt)),
            );
            // A settle built before a link was added must not erase it, so
            // a row with no link leaves the stored link alone.
            let updated = if row.subscription_id.is_some() {
                diesel::update(target).set(&row).execute(&mut conn).await
            } else {
                diesel::update(target)
                    .set((
                        billing_dunning::customer_id.eq(&row.customer_id),
                        billing_dunning::attempt.eq(row.attempt),
                        billing_dunning::next_attempt_at.eq(row.next_attempt_at),
                        billing_dunning::state.eq(&row.state),
                        billing_dunning::updated_at.eq(row.updated_at),
                    ))
                    .execute(&mut conn)
                    .await
            }
            .map_err(|err| db_err("settle_dunning", &err))?;
            Ok(updated == 1)
        })
    }

    fn prune_events(&self, before: Timestamp) -> StoreFuture<'_, u64> {
        Box::pin(async move {
            let mut conn = self.conn().await?;
            let deleted = diesel::delete(
                billing_events::table.filter(billing_events::applied_at.lt(to_naive(before))),
            )
            .execute(&mut conn)
            .await
            .map_err(|err| db_err("prune_events", &err))?;
            Ok(u64::try_from(deleted).unwrap_or(u64::MAX))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_cutoff_is_now_minus_stale_after() {
        let now = Timestamp::from_second(1_700_000_000).expect("valid");
        let cutoff = stale_cutoff(now, Duration::from_secs(300)).expect("cutoff");
        assert_eq!(cutoff.0, to_naive(now).0 - SignedDuration::from_secs(300));
        assert!(stale_cutoff(now, Duration::MAX).is_none());
    }

    #[test]
    fn instants_round_trip_through_utc_wall_clock() {
        let at = Timestamp::from_second(1_700_000_000)
            .expect("valid")
            .checked_add(SignedDuration::from_millis(250))
            .expect("in range");
        assert_eq!(to_utc(to_naive(at)), at);
        assert_eq!(
            to_naive(at).0,
            autumn_web::time::civil::date(2023, 11, 14).at(22, 13, 20, 250_000_000)
        );
    }

    #[test]
    fn wall_clock_past_the_instant_range_saturates() {
        let late = SqlDateTime(autumn_web::time::civil::DateTime::MAX);
        let early = SqlDateTime(autumn_web::time::civil::DateTime::MIN);
        assert_eq!(to_utc(late), Timestamp::MAX);
        assert_eq!(to_utc(early), Timestamp::MIN);
    }

    #[test]
    fn bool_round_trips_through_bigint() {
        assert_eq!(bool_to_int(true), 1);
        assert_eq!(bool_to_int(false), 0);
    }
}
