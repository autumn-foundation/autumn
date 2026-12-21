//! Process-local [`BillingStore`]. Lost on restart. Share one `Arc` between
//! test apps to model a restart.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use autumn_web::time::{SignedDuration, Timestamp};

use super::{
    BillingStore, CustomerUpsert, EventClaim, Guard, InvoiceUpsert, StoreFuture,
    SubscriptionUpsert, Write, guard, guard_subscription,
};
use crate::error::BillingError;
use crate::model::{
    Customer, CustomerId, DunningAttempt, DunningState, Invoice, InvoiceId, ProviderId,
    Subscription, SubscriptionId, SubscriptionStatus,
};

#[derive(Debug, Clone)]
struct LedgerRow {
    #[allow(dead_code, reason = "diagnostic; read by the db store")]
    kind: String,
    claimed_at: Timestamp,
    applied_at: Option<Timestamp>,
}

#[derive(Debug, Default)]
struct Inner {
    events: BTreeMap<String, LedgerRow>,
    customers: BTreeMap<CustomerId, Customer>,
    subscriptions: BTreeMap<SubscriptionId, Subscription>,
    invoices: BTreeMap<InvoiceId, Invoice>,
    dunning: BTreeMap<InvoiceId, DunningAttempt>,
}

/// In-memory mirror store.
#[derive(Debug, Default)]
pub struct MemoryBillingStore {
    inner: Mutex<Inner>,
}

impl MemoryBillingStore {
    /// Build an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build an empty store behind an `Arc`.
    #[must_use]
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>, BillingError> {
        self.inner
            .lock()
            .map_err(|_| BillingError::store("memory store mutex poisoned"))
    }
}

fn ready<'a, T: Send + 'a>(result: Result<T, BillingError>) -> StoreFuture<'a, T> {
    Box::pin(async move { result })
}

impl BillingStore for MemoryBillingStore {
    fn claim_event<'a>(
        &'a self,
        event_id: &'a str,
        kind: &'a str,
        now: Timestamp,
        stale_after: Duration,
    ) -> StoreFuture<'a, EventClaim> {
        ready(self.lock().map(|mut inner| {
            let stale_after = SignedDuration::try_from(stale_after).unwrap_or(SignedDuration::MAX);
            match inner.events.get_mut(event_id) {
                Some(row) if row.applied_at.is_some() => EventClaim::Applied,
                Some(row) if now.duration_since(row.claimed_at) < stale_after => {
                    EventClaim::InFlight
                }
                Some(row) => {
                    row.claimed_at = now;
                    EventClaim::Claimed
                }
                None => {
                    inner.events.insert(
                        event_id.to_owned(),
                        LedgerRow {
                            kind: kind.to_owned(),
                            claimed_at: now,
                            applied_at: None,
                        },
                    );
                    EventClaim::Claimed
                }
            }
        }))
    }

    fn finish_event<'a>(&'a self, event_id: &'a str, now: Timestamp) -> StoreFuture<'a, ()> {
        ready(self.lock().map(|mut inner| {
            if let Some(row) = inner.events.get_mut(event_id) {
                row.applied_at = Some(now);
            }
        }))
    }

    fn release_event<'a>(&'a self, event_id: &'a str) -> StoreFuture<'a, ()> {
        ready(self.lock().map(|mut inner| {
            if inner
                .events
                .get(event_id)
                .is_some_and(|row| row.applied_at.is_none())
            {
                inner.events.remove(event_id);
            }
        }))
    }

    fn applied_event_count(&self) -> StoreFuture<'_, u64> {
        ready(self.lock().map(|inner| {
            u64::try_from(
                inner
                    .events
                    .values()
                    .filter(|row| row.applied_at.is_some())
                    .count(),
            )
            .unwrap_or(u64::MAX)
        }))
    }

    fn upsert_customer(&self, upsert: CustomerUpsert) -> StoreFuture<'_, Customer> {
        ready(self.lock().map(|mut inner| {
            let existing = inner
                .customers
                .values()
                .find(|c| c.provider_customer_id == upsert.provider_customer_id)
                .map(|c| c.id.clone());
            // One customer per user. When this call would link `user_id` and
            // another row already carries it, that row wins unchanged (the
            // database store hits the partial unique index here).
            let links_user = upsert.user_id.is_some()
                && existing
                    .as_ref()
                    .is_none_or(|id| inner.customers.get(id).is_some_and(|c| c.user_id.is_none()));
            if links_user
                && let Some(linked) = inner
                    .customers
                    .values()
                    .find(|c| c.user_id == upsert.user_id)
                    .cloned()
            {
                tracing::info!(
                    customer_id = %linked.id,
                    provider_customer_id = %upsert.provider_customer_id,
                    "🍂 Autumn Billing: user already linked; new provider customer not mirrored"
                );
                return linked;
            }
            let id = existing.unwrap_or_else(|| upsert.new_id.clone());
            let row = inner
                .customers
                .entry(id.clone())
                .or_insert_with(|| Customer {
                    id: id.clone(),
                    user_id: None,
                    provider: upsert.provider.clone(),
                    provider_customer_id: upsert.provider_customer_id.clone(),
                    email: None,
                    created_at: upsert.now,
                    updated_at: upsert.now,
                });
            if row.user_id.is_none() && upsert.user_id.is_some() {
                row.user_id.clone_from(&upsert.user_id);
            }
            if upsert.email.is_some() {
                row.email.clone_from(&upsert.email);
            }
            row.updated_at = upsert.now;
            row.clone()
        }))
    }

    fn customer_by_id<'a>(&'a self, id: &'a CustomerId) -> StoreFuture<'a, Option<Customer>> {
        ready(self.lock().map(|inner| inner.customers.get(id).cloned()))
    }

    fn customer_by_user<'a>(&'a self, user_id: &'a str) -> StoreFuture<'a, Option<Customer>> {
        ready(self.lock().map(|inner| {
            inner
                .customers
                .values()
                .find(|c| c.user_id.as_deref() == Some(user_id))
                .cloned()
        }))
    }

    fn customer_by_provider_id<'a>(
        &'a self,
        provider_customer_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Customer>> {
        ready(self.lock().map(|inner| {
            inner
                .customers
                .values()
                .find(|c| &c.provider_customer_id == provider_customer_id)
                .cloned()
        }))
    }

    fn relink_customer<'a>(
        &'a self,
        id: &'a CustomerId,
        user_id: String,
        now: Timestamp,
    ) -> StoreFuture<'a, Option<Customer>> {
        ready(self.lock().and_then(|mut inner| {
            // Existence first, matching the DB backend: a missing `id` is
            // `Ok(None)` even when `user_id` is already claimed elsewhere —
            // relinking a customer that does not exist is not a conflict.
            if !inner.customers.contains_key(id) {
                return Ok(None);
            }
            if let Some(conflict) = inner
                .customers
                .values()
                .find(|c| c.id != *id && c.user_id.as_deref() == Some(user_id.as_str()))
            {
                return Err(BillingError::Conflict(format!(
                    "user_id {user_id} already links customer {}",
                    conflict.id
                )));
            }
            let Some(row) = inner.customers.get_mut(id) else {
                return Ok(None);
            };
            row.user_id = Some(user_id);
            row.updated_at = now;
            Ok(Some(row.clone()))
        }))
    }

    fn upsert_subscription(
        &self,
        upsert: SubscriptionUpsert,
    ) -> StoreFuture<'_, Write<Subscription>> {
        ready(self.lock().map(|mut inner| {
            let existing = inner
                .subscriptions
                .values()
                .find(|s| s.provider_subscription_id == upsert.provider_subscription_id)
                .cloned();
            if let Some(current) = existing {
                match guard_subscription(current.last_event_at, current.status, &upsert) {
                    Guard::Apply => {}
                    Guard::Unchanged => return Write::Unchanged(current),
                    Guard::Stale => return Write::Stale(current),
                    Guard::Tie => return Write::Tie(current),
                }
                // A snapshot without these fields keeps the stored values.
                let row = Subscription {
                    id: current.id.clone(),
                    customer_id: upsert.customer_id,
                    provider_subscription_id: upsert.provider_subscription_id,
                    provider_price_id: upsert.provider_price_id.or(current.provider_price_id),
                    plan_id: upsert.plan_id.or(current.plan_id),
                    status: upsert.status,
                    quantity: upsert.quantity,
                    current_period_end: upsert.current_period_end.or(current.current_period_end),
                    cancel_at_period_end: upsert.cancel_at_period_end,
                    last_event_at: upsert.occurred_at,
                    created_at: current.created_at,
                    updated_at: upsert.now,
                };
                inner.subscriptions.insert(row.id.clone(), row.clone());
                return Write::Applied(row);
            }
            let row = Subscription {
                id: upsert.new_id,
                customer_id: upsert.customer_id,
                provider_subscription_id: upsert.provider_subscription_id,
                provider_price_id: upsert.provider_price_id,
                plan_id: upsert.plan_id,
                status: upsert.status,
                quantity: upsert.quantity,
                current_period_end: upsert.current_period_end,
                cancel_at_period_end: upsert.cancel_at_period_end,
                last_event_at: upsert.occurred_at,
                created_at: upsert.now,
                updated_at: upsert.now,
            };
            inner.subscriptions.insert(row.id.clone(), row.clone());
            Write::Applied(row)
        }))
    }

    fn subscription_by_id<'a>(
        &'a self,
        id: &'a SubscriptionId,
    ) -> StoreFuture<'a, Option<Subscription>> {
        ready(
            self.lock()
                .map(|inner| inner.subscriptions.get(id).cloned()),
        )
    }

    fn subscription_by_provider_id<'a>(
        &'a self,
        provider_subscription_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Subscription>> {
        ready(self.lock().map(|inner| {
            inner
                .subscriptions
                .values()
                .find(|s| &s.provider_subscription_id == provider_subscription_id)
                .cloned()
        }))
    }

    fn subscriptions_for_customer<'a>(
        &'a self,
        customer_id: &'a CustomerId,
    ) -> StoreFuture<'a, Vec<Subscription>> {
        ready(self.lock().map(|inner| {
            let mut rows: Vec<Subscription> = inner
                .subscriptions
                .values()
                .filter(|s| s.customer_id == *customer_id)
                .cloned()
                .collect();
            rows.sort_by_key(|row| std::cmp::Reverse(row.last_event_at));
            rows
        }))
    }

    fn set_subscription_status<'a>(
        &'a self,
        id: &'a SubscriptionId,
        status: SubscriptionStatus,
        now: Timestamp,
    ) -> StoreFuture<'a, Option<Subscription>> {
        ready(self.lock().map(|mut inner| {
            let row = inner.subscriptions.get_mut(id)?;
            row.status = status;
            row.updated_at = now;
            Some(row.clone())
        }))
    }

    fn upsert_invoice(&self, upsert: InvoiceUpsert) -> StoreFuture<'_, Write<Invoice>> {
        ready(self.lock().map(|mut inner| {
            let existing = inner
                .invoices
                .values()
                .find(|i| i.provider_invoice_id == upsert.provider_invoice_id)
                .cloned();
            if let Some(current) = existing {
                match guard(
                    current.last_event_at,
                    current.status.rank(),
                    false,
                    upsert.occurred_at,
                    upsert.status.rank(),
                ) {
                    Guard::Apply => {}
                    Guard::Unchanged => return Write::Unchanged(current),
                    Guard::Stale | Guard::Tie => return Write::Stale(current),
                }
                let row = Invoice {
                    id: current.id.clone(),
                    customer_id: upsert.customer_id,
                    subscription_id: upsert.subscription_id.or(current.subscription_id),
                    provider_subscription_id: upsert
                        .provider_subscription_id
                        .or(current.provider_subscription_id),
                    provider_invoice_id: upsert.provider_invoice_id,
                    status: upsert.status,
                    amount_due: upsert.amount_due,
                    amount_paid: upsert.amount_paid,
                    attempt_count: upsert.attempt_count,
                    next_payment_attempt: upsert.next_payment_attempt,
                    last_event_at: upsert.occurred_at,
                    created_at: current.created_at,
                    updated_at: upsert.now,
                };
                inner.invoices.insert(row.id.clone(), row.clone());
                return Write::Applied(row);
            }
            let row = Invoice {
                id: upsert.new_id,
                customer_id: upsert.customer_id,
                subscription_id: upsert.subscription_id,
                provider_subscription_id: upsert.provider_subscription_id,
                provider_invoice_id: upsert.provider_invoice_id,
                status: upsert.status,
                amount_due: upsert.amount_due,
                amount_paid: upsert.amount_paid,
                attempt_count: upsert.attempt_count,
                next_payment_attempt: upsert.next_payment_attempt,
                last_event_at: upsert.occurred_at,
                created_at: upsert.now,
                updated_at: upsert.now,
            };
            inner.invoices.insert(row.id.clone(), row.clone());
            Write::Applied(row)
        }))
    }

    fn link_subscription<'a>(
        &'a self,
        provider_subscription_id: &'a ProviderId,
        subscription_id: &'a SubscriptionId,
        now: Timestamp,
    ) -> StoreFuture<'a, ()> {
        ready(self.lock().map(|mut inner| {
            // Invoices already linked here are candidates too: their dunning
            // row may have been opened after the link.
            let mut linked = Vec::new();
            for invoice in inner.invoices.values_mut() {
                if invoice.provider_subscription_id.as_ref() != Some(provider_subscription_id) {
                    continue;
                }
                if invoice.subscription_id.is_none() {
                    invoice.subscription_id = Some(subscription_id.to_owned());
                    invoice.updated_at = now;
                } else if invoice.subscription_id.as_ref() != Some(subscription_id) {
                    continue;
                }
                linked.push(invoice.id.clone());
            }
            for id in linked {
                if let Some(row) = inner.dunning.get_mut(&id)
                    && row.subscription_id.is_none()
                    && matches!(row.state, DunningState::Pending | DunningState::Running)
                {
                    row.subscription_id = Some(subscription_id.to_owned());
                    row.updated_at = now;
                }
            }
        }))
    }

    fn invoice_by_id<'a>(&'a self, id: &'a InvoiceId) -> StoreFuture<'a, Option<Invoice>> {
        ready(self.lock().map(|inner| inner.invoices.get(id).cloned()))
    }

    fn invoice_by_provider_id<'a>(
        &'a self,
        provider_invoice_id: &'a ProviderId,
    ) -> StoreFuture<'a, Option<Invoice>> {
        ready(self.lock().map(|inner| {
            inner
                .invoices
                .values()
                .find(|i| &i.provider_invoice_id == provider_invoice_id)
                .cloned()
        }))
    }

    fn upsert_dunning(&self, attempt: DunningAttempt) -> StoreFuture<'_, ()> {
        ready(self.lock().map(|mut inner| {
            inner.dunning.insert(attempt.invoice_id.clone(), attempt);
        }))
    }

    fn dunning_by_invoice<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
    ) -> StoreFuture<'a, Option<DunningAttempt>> {
        ready(
            self.lock()
                .map(|inner| inner.dunning.get(invoice_id).cloned()),
        )
    }

    fn claim_dunning_attempt<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
        attempt: i64,
        now: Timestamp,
    ) -> StoreFuture<'a, bool> {
        ready(self.lock().map(|mut inner| {
            let Some(row) = inner.dunning.get_mut(invoice_id) else {
                return false;
            };
            if row.state != DunningState::Pending || row.attempt != attempt {
                return false;
            }
            row.state = DunningState::Running;
            row.updated_at = now;
            true
        }))
    }

    fn open_dunning(&self) -> StoreFuture<'_, Vec<DunningAttempt>> {
        ready(self.lock().map(|inner| {
            let mut rows: Vec<DunningAttempt> = inner
                .dunning
                .values()
                .filter(|d| matches!(d.state, DunningState::Pending | DunningState::Running))
                .cloned()
                .collect();
            rows.sort_by_key(|d| d.next_attempt_at);
            rows
        }))
    }

    fn open_dunning_for_subscription<'a>(
        &'a self,
        subscription_id: &'a SubscriptionId,
    ) -> StoreFuture<'a, Vec<DunningAttempt>> {
        ready(self.lock().map(|inner| {
            let mut rows: Vec<DunningAttempt> = inner
                .dunning
                .values()
                .filter(|d| {
                    d.subscription_id.as_ref() == Some(subscription_id)
                        && matches!(d.state, DunningState::Pending | DunningState::Running)
                })
                .cloned()
                .collect();
            rows.sort_by_key(|d| d.next_attempt_at);
            rows
        }))
    }

    fn settle_dunning<'a>(
        &'a self,
        invoice_id: &'a InvoiceId,
        expected_attempt: i64,
        from: &'a [DunningState],
        row: DunningAttempt,
    ) -> StoreFuture<'a, bool> {
        ready(self.lock().map(|mut inner| {
            let Some(current) = inner.dunning.get_mut(invoice_id) else {
                return false;
            };
            if current.attempt != expected_attempt || !from.contains(&current.state) {
                return false;
            }
            // A settle built before a link was added must not erase it.
            let linked = current.subscription_id.take();
            *current = row;
            if current.subscription_id.is_none() {
                current.subscription_id = linked;
            }
            true
        }))
    }

    fn prune_events(&self, before: Timestamp) -> StoreFuture<'_, u64> {
        ready(self.lock().map(|mut inner| {
            let len_before = inner.events.len();
            inner
                .events
                .retain(|_, row| row.applied_at.is_none_or(|applied| applied >= before));
            u64::try_from(len_before.saturating_sub(inner.events.len())).unwrap_or(u64::MAX)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DunningState, SubscriptionStatus};
    use crate::plan::PlanId;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_700_000_000 + secs).unwrap()
    }

    fn upsert(status: SubscriptionStatus, occurred: i64) -> SubscriptionUpsert {
        SubscriptionUpsert {
            new_id: format!("local-{occurred}").into(),
            customer_id: "cust".into(),
            provider_subscription_id: ProviderId::new("sub_1"),
            provider_price_id: Some(ProviderId::new("price_pro")),
            plan_id: Some(PlanId::new("pro")),
            status,
            quantity: 1,
            current_period_end: None,
            cancel_at_period_end: false,
            occurred_at: at(occurred),
            authoritative: false,
            check_ties: false,
            now: at(1000),
        }
    }

    #[tokio::test]
    async fn claim_is_once_until_released() {
        let store = MemoryBillingStore::new();
        let ttl = Duration::from_secs(300);
        assert_eq!(
            store.claim_event("evt_1", "x", at(0), ttl).await.unwrap(),
            EventClaim::Claimed
        );
        assert_eq!(
            store.claim_event("evt_1", "x", at(1), ttl).await.unwrap(),
            EventClaim::InFlight
        );
        store.release_event("evt_1").await.unwrap();
        assert_eq!(
            store.claim_event("evt_1", "x", at(2), ttl).await.unwrap(),
            EventClaim::Claimed
        );
        store.finish_event("evt_1", at(3)).await.unwrap();
        store.release_event("evt_1").await.unwrap();
        assert_eq!(
            store.claim_event("evt_1", "x", at(4), ttl).await.unwrap(),
            EventClaim::Applied
        );
        assert_eq!(store.applied_event_count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn stale_processing_claim_is_reclaimable() {
        let store = MemoryBillingStore::new();
        let ttl = Duration::from_secs(300);
        store.claim_event("evt_1", "x", at(0), ttl).await.unwrap();
        assert_eq!(
            store.claim_event("evt_1", "x", at(301), ttl).await.unwrap(),
            EventClaim::Claimed
        );
    }

    #[tokio::test]
    async fn older_event_never_overwrites_newer_state() {
        let store = MemoryBillingStore::new();
        let deleted = store
            .upsert_subscription(upsert(SubscriptionStatus::Canceled, 200))
            .await
            .unwrap();
        assert!(deleted.is_applied());
        let late = store
            .upsert_subscription(upsert(SubscriptionStatus::Active, 100))
            .await
            .unwrap();
        assert!(!late.is_applied());
        assert_eq!(late.into_inner().status, SubscriptionStatus::Canceled);
    }

    #[tokio::test]
    async fn same_instant_prefers_higher_rank() {
        let store = MemoryBillingStore::new();
        store
            .upsert_subscription(upsert(SubscriptionStatus::Canceled, 100))
            .await
            .unwrap();
        let w = store
            .upsert_subscription(upsert(SubscriptionStatus::Active, 100))
            .await
            .unwrap();
        assert!(!w.is_applied());

        let store = MemoryBillingStore::new();
        store
            .upsert_subscription(upsert(SubscriptionStatus::Active, 100))
            .await
            .unwrap();
        let w = store
            .upsert_subscription(upsert(SubscriptionStatus::Canceled, 100))
            .await
            .unwrap();
        assert!(w.is_applied());
    }

    #[tokio::test]
    async fn customer_link_is_never_replaced() {
        let store = MemoryBillingStore::new();
        let first = CustomerUpsert::new("c1", "stripe", "cus_1", at(0)).with_user("7");
        let c = store.upsert_customer(first).await.unwrap();
        assert_eq!(c.user_id.as_deref(), Some("7"));
        let again = CustomerUpsert::new("c2", "stripe", "cus_1", at(1))
            .with_user("8")
            .with_email("a@b.c");
        let c = store.upsert_customer(again).await.unwrap();
        assert_eq!(c.id, "c1");
        assert_eq!(c.user_id.as_deref(), Some("7"));
        assert_eq!(c.email.as_deref(), Some("a@b.c"));
        assert!(store.customer_by_user("7").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn dunning_claim_is_compare_and_set() {
        let store = MemoryBillingStore::new();
        store
            .upsert_dunning(DunningAttempt {
                invoice_id: "inv".into(),
                customer_id: "c".into(),
                subscription_id: None,
                attempt: 1,
                next_attempt_at: at(10),
                state: DunningState::Pending,
                updated_at: at(0),
            })
            .await
            .unwrap();
        assert!(
            !store
                .claim_dunning_attempt(&"inv".into(), 2, at(1))
                .await
                .unwrap()
        );
        assert!(
            store
                .claim_dunning_attempt(&"inv".into(), 1, at(1))
                .await
                .unwrap()
        );
        assert!(
            !store
                .claim_dunning_attempt(&"inv".into(), 1, at(2))
                .await
                .unwrap()
        );
        assert_eq!(store.open_dunning().await.unwrap().len(), 1);
    }
}
