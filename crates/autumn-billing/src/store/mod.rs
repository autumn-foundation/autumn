//! The mirror store: customers, subscriptions, invoices, the event ledger
//! and the dunning schedule.
//!
//! Two implementations: [`MemoryBillingStore`] (tests, DB-less apps) and
//! [`DbBillingStore`] (Postgres / `SQLite` through `RuntimeConnection`).
//! The ordering guard for upserts lives in the store: an upsert applies only
//! when `guard` says so.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use autumn_web::time::Timestamp;

use crate::error::BillingError;
use crate::model::{
    Customer, CustomerId, DunningAttempt, DunningState, Invoice, InvoiceId, InvoiceStatus,
    ProviderId, Subscription, SubscriptionId, SubscriptionStatus,
};
use crate::money::Money;
use crate::plan::PlanId;

pub mod memory;
pub use memory::MemoryBillingStore;

#[cfg(feature = "db")]
pub mod db;
#[cfg(feature = "db")]
pub use db::DbBillingStore;

/// Boxed future returned by store calls.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, BillingError>> + Send + 'a>>;

/// Result of claiming an event id in the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventClaim {
    /// First delivery: the caller owns processing.
    Claimed,
    /// Already applied. Acknowledge the redelivery.
    Applied,
    /// Claimed by another delivery that has not finished. Do not
    /// acknowledge: that delivery can still fail and release the claim.
    InFlight,
}

/// Result of a guarded upsert.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Write<T> {
    /// The row was inserted or updated.
    Applied(T),
    /// The same event was already applied (same instant, same status).
    /// Nothing was written. `T` is the stored row.
    Unchanged(T),
    /// A newer event was already applied. Nothing was written. `T` is the
    /// stored row.
    Stale(T),
    /// A subscription write with [`SubscriptionUpsert::with_tie_check`] met a
    /// stored row at the same instant with a different live status. Nothing
    /// was written. `T` is the stored row. Only subscription writes return
    /// this.
    Tie(T),
}

impl<T> Write<T> {
    /// The stored row after the call.
    #[must_use]
    pub fn into_inner(self) -> T {
        match self {
            Self::Applied(row) | Self::Unchanged(row) | Self::Stale(row) | Self::Tie(row) => row,
        }
    }

    /// The stored row after the call, by reference.
    #[must_use]
    pub const fn as_inner(&self) -> &T {
        match self {
            Self::Applied(row) | Self::Unchanged(row) | Self::Stale(row) | Self::Tie(row) => row,
        }
    }

    /// `true` when the row changed.
    #[must_use]
    pub const fn is_applied(&self) -> bool {
        matches!(self, Self::Applied(_))
    }

    /// `true` when the event was already applied, so its side effects can
    /// run again without a write.
    #[must_use]
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged(_))
    }

    /// `true` when the write found a same-instant tie and wrote nothing.
    #[must_use]
    pub const fn is_tie(&self) -> bool {
        matches!(self, Self::Tie(_))
    }

    /// The row wrapped in the same variant, or the first error.
    pub(crate) fn try_map<U, E>(self, f: impl FnOnce(T) -> Result<U, E>) -> Result<Write<U>, E> {
        Ok(match self {
            Self::Applied(row) => Write::Applied(f(row)?),
            Self::Unchanged(row) => Write::Unchanged(f(row)?),
            Self::Stale(row) => Write::Stale(f(row)?),
            Self::Tie(row) => Write::Tie(f(row)?),
        })
    }
}

/// Decision of the ordering guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Guard {
    /// Write the incoming snapshot.
    Apply,
    /// The incoming snapshot is the stored one. Do not write.
    Unchanged,
    /// The stored snapshot is newer. Do not write.
    Stale,
    /// Same instant, different live status, and the caller asked to be told.
    /// Do not write. Subscriptions only.
    Tie,
}

/// Ordering guard shared by every store.
///
/// Apply when the incoming event is newer, or is at the same instant and its
/// status ranks higher. The same instant and rank is a redelivery. Never
/// leave a terminal status.
#[must_use]
pub(crate) fn guard(
    existing_at: Timestamp,
    existing_rank: u8,
    existing_terminal: bool,
    incoming_at: Timestamp,
    incoming_rank: u8,
) -> Guard {
    if incoming_at == existing_at && incoming_rank == existing_rank {
        return Guard::Unchanged;
    }
    if existing_terminal {
        return Guard::Stale;
    }
    if incoming_at > existing_at || (incoming_at == existing_at && incoming_rank > existing_rank) {
        Guard::Apply
    } else {
        Guard::Stale
    }
}

/// [`guard`] for the subscription write `incoming`.
///
/// An authoritative write (see [`SubscriptionUpsert::authoritative`]) replaces
/// the stored row at the SAME instant. The provider's answer then settles a
/// tie, not the ranking. That includes an equal status: the lookup may differ
/// in quantity, price, period end or cancellation. It never leaves a terminal
/// status, never goes back in time, and does not move the stored instant.
///
/// With [`SubscriptionUpsert::check_ties`], a non-authoritative write at the stored instant with a
/// different live status is a [`Guard::Tie`] and not ranked. The check and the
/// write are one atomic step, so two concurrent writers cannot both miss it.
#[must_use]
pub(crate) fn guard_subscription(
    existing_at: Timestamp,
    existing_status: SubscriptionStatus,
    incoming: &SubscriptionUpsert,
) -> Guard {
    let incoming_at = incoming.occurred_at;
    let incoming_status = incoming.status;
    let (authoritative, check_ties) = (incoming.authoritative, incoming.check_ties);
    let existing_terminal = existing_status.is_terminal();
    if authoritative && !existing_terminal && incoming_at == existing_at {
        return Guard::Apply;
    }
    if check_ties
        && incoming_at == existing_at
        && incoming_status != existing_status
        && !existing_terminal
        && !incoming_status.is_terminal()
    {
        return Guard::Tie;
    }
    guard(
        existing_at,
        existing_status.rank(),
        existing_terminal,
        incoming_at,
        incoming_status.rank(),
    )
}

/// Customer upsert keyed by `provider_customer_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CustomerUpsert {
    /// Local id used when the row is inserted.
    pub new_id: CustomerId,
    /// Provider name.
    pub provider: String,
    /// Provider customer id (the key).
    pub provider_customer_id: ProviderId,
    /// Link to this user. Never replaces an existing link.
    pub user_id: Option<String>,
    /// Email. Replaces the stored email when `Some`.
    pub email: Option<String>,
    /// App clock.
    pub now: Timestamp,
}

impl CustomerUpsert {
    /// Build an upsert.
    #[must_use]
    pub fn new(
        new_id: impl Into<CustomerId>,
        provider: impl Into<String>,
        provider_customer_id: impl Into<ProviderId>,
        now: Timestamp,
    ) -> Self {
        Self {
            new_id: new_id.into(),
            provider: provider.into(),
            provider_customer_id: provider_customer_id.into(),
            user_id: None,
            email: None,
            now,
        }
    }

    /// Link the user.
    #[must_use]
    pub fn with_user(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    /// Set the email.
    #[must_use]
    pub fn with_email(mut self, email: impl Into<String>) -> Self {
        self.email = Some(email.into());
        self
    }
}

/// Subscription upsert keyed by `provider_subscription_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SubscriptionUpsert {
    /// Local id used when the row is inserted.
    pub new_id: SubscriptionId,
    /// Local customer id.
    pub customer_id: CustomerId,
    /// Provider subscription id (the key).
    pub provider_subscription_id: ProviderId,
    /// Provider price id.
    pub provider_price_id: Option<ProviderId>,
    /// Resolved plan.
    pub plan_id: Option<PlanId>,
    /// Status.
    pub status: SubscriptionStatus,
    /// Seat quantity.
    pub quantity: i64,
    /// Period end.
    pub current_period_end: Option<Timestamp>,
    /// Cancels at period end.
    pub cancel_at_period_end: bool,
    /// Provider event time (ordering key).
    pub occurred_at: Timestamp,
    /// The state was read from the provider (not decoded from one event), so
    /// it settles a same-instant tie instead of being ranked against it. See
    /// [`SubscriptionUpsert::with_authoritative`].
    pub authoritative: bool,
    /// Report a same-instant tie as [`Write::Tie`] instead of ranking it. See
    /// [`SubscriptionUpsert::with_tie_check`].
    pub check_ties: bool,
    /// App clock.
    pub now: Timestamp,
}

impl SubscriptionUpsert {
    /// Build an upsert with quantity 1 and no plan, price or period end.
    #[must_use]
    pub fn new(
        new_id: impl Into<SubscriptionId>,
        customer_id: impl Into<CustomerId>,
        provider_subscription_id: impl Into<ProviderId>,
        status: SubscriptionStatus,
        occurred_at: Timestamp,
        now: Timestamp,
    ) -> Self {
        Self {
            new_id: new_id.into(),
            customer_id: customer_id.into(),
            provider_subscription_id: provider_subscription_id.into(),
            provider_price_id: None,
            plan_id: None,
            status,
            quantity: 1,
            current_period_end: None,
            cancel_at_period_end: false,
            occurred_at,
            authoritative: false,
            check_ties: false,
            now,
        }
    }

    /// Mark this as the provider's current state, read by a lookup. At the
    /// same `occurred_at` as the stored row it replaces a different, non-terminal
    /// status instead of being ranked against it.
    #[must_use]
    pub const fn with_authoritative(mut self) -> Self {
        self.authoritative = true;
        self
    }

    /// Ask the store to report a tie. At the same `occurred_at` as the stored
    /// row, a different live status writes nothing and returns [`Write::Tie`].
    /// The store decides this inside the write, so it holds for concurrent
    /// writers. Without it, the ranking decides, as before.
    #[must_use]
    pub const fn with_tie_check(mut self) -> Self {
        self.check_ties = true;
        self
    }

    /// Set the provider price id.
    #[must_use]
    pub fn with_price(mut self, price_id: impl Into<ProviderId>) -> Self {
        self.provider_price_id = Some(price_id.into());
        self
    }

    /// Set the resolved plan.
    #[must_use]
    pub fn with_plan(mut self, plan_id: impl Into<PlanId>) -> Self {
        self.plan_id = Some(plan_id.into());
        self
    }

    /// Set the quantity.
    #[must_use]
    pub const fn with_quantity(mut self, quantity: i64) -> Self {
        self.quantity = quantity;
        self
    }

    /// Set the period end.
    #[must_use]
    pub const fn with_period_end(mut self, end: Timestamp) -> Self {
        self.current_period_end = Some(end);
        self
    }

    /// Set `cancel_at_period_end`.
    #[must_use]
    pub const fn with_cancel_at_period_end(mut self, cancel: bool) -> Self {
        self.cancel_at_period_end = cancel;
        self
    }
}

/// Invoice upsert keyed by `provider_invoice_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct InvoiceUpsert {
    /// Local id used when the row is inserted.
    pub new_id: InvoiceId,
    /// Local customer id.
    pub customer_id: CustomerId,
    /// Local subscription id.
    pub subscription_id: Option<SubscriptionId>,
    /// Provider subscription id. `None` keeps the stored value.
    pub provider_subscription_id: Option<ProviderId>,
    /// Provider invoice id (the key).
    pub provider_invoice_id: ProviderId,
    /// Status.
    pub status: InvoiceStatus,
    /// Amount due.
    pub amount_due: Money,
    /// Amount paid.
    pub amount_paid: Money,
    /// Provider attempt count.
    pub attempt_count: i64,
    /// Provider next attempt.
    pub next_payment_attempt: Option<Timestamp>,
    /// Provider event time (ordering key).
    pub occurred_at: Timestamp,
    /// App clock.
    pub now: Timestamp,
}

impl InvoiceUpsert {
    /// Build an upsert with no subscription, attempt count 0 and no next attempt.
    #[must_use]
    #[allow(clippy::too_many_arguments, reason = "every field is required")]
    pub fn new(
        new_id: impl Into<InvoiceId>,
        customer_id: impl Into<CustomerId>,
        provider_invoice_id: impl Into<ProviderId>,
        status: InvoiceStatus,
        amount_due: Money,
        amount_paid: Money,
        occurred_at: Timestamp,
        now: Timestamp,
    ) -> Self {
        Self {
            new_id: new_id.into(),
            customer_id: customer_id.into(),
            subscription_id: None,
            provider_subscription_id: None,
            provider_invoice_id: provider_invoice_id.into(),
            status,
            amount_due,
            amount_paid,
            attempt_count: 0,
            next_payment_attempt: None,
            occurred_at,
            now,
        }
    }

    /// Set the local subscription id.
    #[must_use]
    pub fn with_subscription(mut self, subscription_id: impl Into<SubscriptionId>) -> Self {
        self.subscription_id = Some(subscription_id.into());
        self
    }

    /// Set the provider subscription id.
    #[must_use]
    pub fn with_provider_subscription(mut self, id: impl Into<ProviderId>) -> Self {
        self.provider_subscription_id = Some(id.into());
        self
    }

    /// Set the provider attempt count.
    #[must_use]
    pub const fn with_attempt_count(mut self, count: i64) -> Self {
        self.attempt_count = count;
        self
    }

    /// Set the provider's next attempt time.
    #[must_use]
    pub const fn with_next_payment_attempt(mut self, at: Timestamp) -> Self {
        self.next_payment_attempt = Some(at);
        self
    }
}

/// The mirror store.
///
/// Object safe. Every method is idempotent so a retried reconcile converges.
pub trait BillingStore: Send + Sync + 'static {
    // ── Event ledger ────────────────────────────────────────────────────

    /// Claim `event_id`. Returns [`EventClaim::Applied`] for a finished row
    /// and [`EventClaim::InFlight`] for an unfinished one. A row in
    /// `processing` older than `stale_after` is re-claimable (the previous
    /// owner died).
    fn claim_event<'a>(
        &'a self,
        event_id: &'a str,
        kind: &'a str,
        now: Timestamp,
        stale_after: Duration,
    ) -> StoreFuture<'a, EventClaim>;

    /// Mark `event_id` applied.
    fn finish_event<'a>(&'a self, event_id: &'a str, now: Timestamp) -> StoreFuture<'a, ()>;

    /// Drop the claim so the provider's redelivery is processed again.
    fn release_event<'a>(&'a self, event_id: &'a str) -> StoreFuture<'a, ()>;

    /// Number of events in the ledger with `applied` set.
    fn applied_event_count(&self) -> StoreFuture<'_, u64>;

    // ── Customers ───────────────────────────────────────────────────────

    /// Insert or update a customer.
    fn upsert_customer(&self, upsert: CustomerUpsert) -> StoreFuture<'_, Customer>;

    /// Find by local id.
    fn customer_by_id<'a>(&'a self, id: &'a CustomerId) -> StoreFuture<'a, Option<Customer>>;

    /// Find the customer linked to `user_id`.
    fn customer_by_user<'a>(&'a self, user_id: &'a str) -> StoreFuture<'a, Option<Customer>>;

    /// Find by provider customer id.
    fn customer_by_provider_id<'a>(
        &'a self,
        provider_customer_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Customer>>;

    /// Overwrite the `user_id` link on the customer keyed by `id`, even when
    /// one is already set — [`upsert_customer`](BillingStore::upsert_customer)
    /// deliberately refuses that (see its "never replaces an existing link"
    /// doc). For operator-driven identity migrations only (e.g. relinking a
    /// row created before `[tenancy]` was enabled to its new tenant-scoped
    /// id, via [`crate::gate::scope_identity`]) — never call this from
    /// request-handling or webhook code, where an unconditional overwrite
    /// would let a confused deputy or a replayed request silently reassign a
    /// paying customer to a different user.
    ///
    /// `Ok(None)` when no customer with this `id` exists.
    ///
    /// # Errors
    ///
    /// Returns [`BillingError::Conflict`] when `user_id` already links a
    /// different customer (the same partial-unique constraint
    /// [`upsert_customer`](BillingStore::upsert_customer) observes).
    ///
    /// Defaulted to [`BillingError::Unsupported`] so a `BillingStore`
    /// implemented outside this crate before this method existed keeps
    /// compiling unchanged — adding a method to a `pub trait` without a
    /// default is a breaking change for every external implementor,
    /// tenancy or not. [`MemoryBillingStore`] and [`DbBillingStore`]
    /// (`crate::store::db`, `feature = "db"`) both override it; a custom
    /// store wanting operator-driven relinking should too.
    fn relink_customer<'a>(
        &'a self,
        id: &'a CustomerId,
        user_id: String,
        now: Timestamp,
    ) -> StoreFuture<'a, Option<Customer>> {
        let _ = (id, user_id, now);
        Box::pin(std::future::ready(Err(BillingError::Unsupported(
            "relink_customer (this BillingStore has not implemented it)",
        ))))
    }

    // ── Subscriptions ───────────────────────────────────────────────────

    /// Guarded insert or update.
    fn upsert_subscription(
        &self,
        upsert: SubscriptionUpsert,
    ) -> StoreFuture<'_, Write<Subscription>>;

    /// Find by local id.
    fn subscription_by_id<'a>(
        &'a self,
        id: &'a SubscriptionId,
    ) -> StoreFuture<'a, Option<Subscription>>;

    /// Find by provider subscription id.
    fn subscription_by_provider_id<'a>(
        &'a self,
        provider_subscription_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Subscription>>;

    /// All subscriptions of a customer, newest `last_event_at` first.
    fn subscriptions_for_customer<'a>(
        &'a self,
        customer_id: &'a CustomerId,
    ) -> StoreFuture<'a, Vec<Subscription>>;

    /// Set the status without an ordering guard (local decision, e.g. dunning exhausted).
    fn set_subscription_status<'a>(
        &'a self,
        id: &'a SubscriptionId,
        status: SubscriptionStatus,
        now: Timestamp,
    ) -> StoreFuture<'a, Option<Subscription>>;

    // ── Invoices ────────────────────────────────────────────────────────

    /// Guarded insert or update.
    fn upsert_invoice(&self, upsert: InvoiceUpsert) -> StoreFuture<'_, Write<Invoice>>;

    /// Find by local id.
    fn invoice_by_id<'a>(&'a self, id: &'a InvoiceId) -> StoreFuture<'a, Option<Invoice>>;

    /// Find by provider invoice id.
    fn invoice_by_provider_id<'a>(
        &'a self,
        provider_invoice_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Invoice>>;

    /// Link the invoices of `provider_subscription_id` that have no local
    /// subscription to `subscription_id`. Link the unlinked `Pending` or
    /// `Running` dunning rows of those invoices, and of invoices already
    /// linked to `subscription_id`. Other links stay. Idempotent.
    ///
    /// The default is a no-op. An older store still compiles and keeps the
    /// old behavior. A custom store must override this method to get the fix.
    fn link_subscription<'a>(
        &'a self,
        provider_subscription_id: &'a ProviderId,
        subscription_id: &'a SubscriptionId,
        now: Timestamp,
    ) -> StoreFuture<'a, ()> {
        let _ = (provider_subscription_id, subscription_id, now);
        Box::pin(std::future::ready(Ok(())))
    }

    // ── Dunning ─────────────────────────────────────────────────────────

    /// Insert or replace the schedule row for `attempt.invoice_id`.
    fn upsert_dunning(&self, attempt: DunningAttempt) -> StoreFuture<'_, ()>;

    /// The schedule row for a local invoice id.
    fn dunning_by_invoice<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
    ) -> StoreFuture<'a, Option<DunningAttempt>>;

    /// Compare-and-set `Pending` → `Running` when the row's attempt equals
    /// `attempt`. Returns `true` when this caller won.
    fn claim_dunning_attempt<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
        attempt: i64,
        now: Timestamp,
    ) -> StoreFuture<'a, bool>;

    /// Every row in `Pending` or `Running`, ordered by `next_attempt_at`.
    fn open_dunning(&self) -> StoreFuture<'_, Vec<DunningAttempt>>;

    /// Every row of `subscription_id` in `Pending` or `Running`, ordered by
    /// `next_attempt_at`. Unlike [`open_dunning`](Self::open_dunning), this
    /// is scoped to one subscription: a canceled subscription has to close
    /// its own open rows, not read the whole table to find them.
    fn open_dunning_for_subscription<'a>(
        &'a self,
        subscription_id: &'a SubscriptionId,
    ) -> StoreFuture<'a, Vec<DunningAttempt>>;

    /// Compare-and-set write of `row`: applied only when the stored row for
    /// `invoice_id` is in one of `from` at `expected_attempt`. Returns
    /// `true` when the row was written.
    fn settle_dunning<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
        expected_attempt: i64,
        from: &'a [DunningState],
        row: DunningAttempt,
    ) -> StoreFuture<'a, bool>;

    // ── Retention ───────────────────────────────────────────────────────

    /// Delete applied ledger rows with `applied_at < before`. In-flight
    /// claims are kept. Returns the number of rows deleted.
    fn prune_events(&self, before: Timestamp) -> StoreFuture<'_, u64>;
}
