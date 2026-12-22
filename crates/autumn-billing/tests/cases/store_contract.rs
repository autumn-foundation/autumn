//! Contract suite for [`BillingStore`].
//!
//! Every property is one `pub async fn` over `&dyn BillingStore`, so the
//! same suite runs against `MemoryBillingStore` here and against
//! `DbBillingStore` in `tests/mirror_db.rs` (Postgres) and
//! `tests/mirror_sqlite.rs` (`SQLite`), which include this file by path. Each property uses its own id prefix, so the whole suite can run
//! on one shared store through [`run_contract`].
//!
//! Ids are fixed strings: the store never mints ids.

#![allow(dead_code, reason = "each binary uses a subset of the suite")]

use std::time::Duration;

use autumn_billing::model::{DunningAttempt, DunningState, InvoiceStatus};
use autumn_billing::store::{CustomerUpsert, EventClaim, InvoiceUpsert, SubscriptionUpsert};
use autumn_billing::{
    BillingError, BillingStore, Currency, CustomerId, InvoiceId, MemoryBillingStore, Money, PlanId,
    ProviderId, SubscriptionId, SubscriptionStatus,
};
use autumn_web::time::Timestamp;

/// A fixed instant plus `secs`.
pub fn at(secs: i64) -> Timestamp {
    Timestamp::from_second(1_700_000_000 + secs).expect("valid timestamp")
}

const STALE: Duration = Duration::from_secs(300);

/// Insert a customer and return its local id.
async fn seed_customer(store: &dyn BillingStore, prefix: &str, user: Option<&str>) -> String {
    let mut upsert = CustomerUpsert::new(
        format!("{prefix}-cust"),
        "stripe",
        format!("cus_{prefix}"),
        at(0),
    );
    if let Some(user) = user {
        upsert = upsert.with_user(user);
    }
    store
        .upsert_customer(upsert)
        .await
        .expect("customer")
        .id
        .into_string()
}

fn sub_upsert(
    prefix: &str,
    customer_id: &str,
    key: &str,
    status: SubscriptionStatus,
    occurred: i64,
) -> SubscriptionUpsert {
    SubscriptionUpsert::new(
        format!("{prefix}-sub-{key}-{occurred}"),
        customer_id,
        format!("sub_{prefix}_{key}"),
        status,
        at(occurred),
        at(1000),
    )
    .with_price("price_pro")
    .with_plan(PlanId::new("pro"))
    .with_period_end(at(occurred + 86_400))
}

fn invoice_upsert(
    prefix: &str,
    customer_id: &str,
    key: &str,
    status: InvoiceStatus,
    occurred: i64,
) -> InvoiceUpsert {
    InvoiceUpsert::new(
        format!("{prefix}-inv-{key}-{occurred}"),
        customer_id,
        format!("in_{prefix}_{key}"),
        status,
        Money::from_minor(1999, Currency::USD),
        Money::zero(Currency::USD),
        at(occurred),
        at(1000),
    )
    .with_attempt_count(1)
}

fn dunning(
    prefix: &str,
    key: &str,
    attempt: i64,
    next: i64,
    state: DunningState,
) -> DunningAttempt {
    DunningAttempt::new(
        format!("{prefix}-inv-{key}"),
        format!("{prefix}-cust"),
        attempt,
        at(next),
        state,
        at(0),
    )
}

// ── Ledger ──────────────────────────────────────────────────────────────

/// A claim is granted once; a finished claim stays a duplicate forever.
pub async fn ledger_claim_finish_and_release(store: &dyn BillingStore) {
    let id = "ledger-a-evt";
    assert_eq!(
        store.claim_event(id, "k", at(0), STALE).await.unwrap(),
        EventClaim::Claimed
    );
    assert_eq!(
        store.claim_event(id, "k", at(1), STALE).await.unwrap(),
        EventClaim::InFlight,
        "an in-flight claim blocks redelivery"
    );
    store.release_event(id).await.unwrap();
    assert_eq!(
        store.claim_event(id, "k", at(2), STALE).await.unwrap(),
        EventClaim::Claimed,
        "a released claim is re-claimable"
    );
    store.finish_event(id, at(3)).await.unwrap();
    assert_eq!(
        store.claim_event(id, "k", at(4), STALE).await.unwrap(),
        EventClaim::Applied
    );
    store.release_event(id).await.unwrap();
    assert_eq!(
        store.claim_event(id, "k", at(5), STALE).await.unwrap(),
        EventClaim::Applied,
        "release never drops an applied row"
    );
}

/// A claim in `processing` older than `stale_after` is re-claimable.
pub async fn ledger_stale_claim_is_reclaimable(store: &dyn BillingStore) {
    let id = "ledger-b-evt";
    assert_eq!(
        store.claim_event(id, "k", at(0), STALE).await.unwrap(),
        EventClaim::Claimed
    );
    assert_eq!(
        store.claim_event(id, "k", at(299), STALE).await.unwrap(),
        EventClaim::InFlight,
        "younger than stale_after"
    );
    assert_eq!(
        store.claim_event(id, "k", at(301), STALE).await.unwrap(),
        EventClaim::Claimed,
        "older than stale_after"
    );
    assert_eq!(
        store.claim_event(id, "k", at(302), STALE).await.unwrap(),
        EventClaim::InFlight,
        "the re-claim refreshed claimed_at"
    );
}

/// `applied_event_count` counts finished claims only.
pub async fn ledger_applied_count(store: &dyn BillingStore) {
    let before = store.applied_event_count().await.unwrap();
    store
        .claim_event("ledger-c-1", "k", at(0), STALE)
        .await
        .unwrap();
    store
        .claim_event("ledger-c-2", "k", at(0), STALE)
        .await
        .unwrap();
    store
        .claim_event("ledger-c-3", "k", at(0), STALE)
        .await
        .unwrap();
    store.finish_event("ledger-c-1", at(1)).await.unwrap();
    store.finish_event("ledger-c-2", at(1)).await.unwrap();
    store.finish_event("ledger-c-2", at(2)).await.unwrap();
    store.finish_event("ledger-c-missing", at(2)).await.unwrap();
    assert_eq!(store.applied_event_count().await.unwrap(), before + 2);
}

// ── Customers ───────────────────────────────────────────────────────────

/// The upsert key is the provider customer id; `new_id` is used on insert only.
pub async fn customer_upsert_keyed_by_provider_id(store: &dyn BillingStore) {
    let first = store
        .upsert_customer(
            CustomerUpsert::new("cust-a-1", "stripe", "cus_cust_a", at(0)).with_email("a@x.test"),
        )
        .await
        .unwrap();
    assert_eq!(first.id, "cust-a-1");
    assert_eq!(first.provider, "stripe");
    assert_eq!(first.provider_customer_id, ProviderId::new("cus_cust_a"));
    assert_eq!(first.email.as_deref(), Some("a@x.test"));
    assert_eq!(first.user_id, None);
    assert_eq!(first.created_at, at(0));
    assert_eq!(first.updated_at, at(0));

    let again = store
        .upsert_customer(CustomerUpsert::new(
            "cust-a-2",
            "stripe",
            "cus_cust_a",
            at(5),
        ))
        .await
        .unwrap();
    assert_eq!(again.id, "cust-a-1", "the existing row is kept");
    assert_eq!(
        again.email.as_deref(),
        Some("a@x.test"),
        "None keeps the email"
    );
    assert_eq!(again.created_at, at(0));
    assert_eq!(again.updated_at, at(5));
    assert!(
        store
            .customer_by_id(&"cust-a-2".into())
            .await
            .unwrap()
            .is_none()
    );
}

/// A user link is set once and never replaced; an email is replaced.
pub async fn customer_link_never_replaced_email_replaced(store: &dyn BillingStore) {
    let unlinked = store
        .upsert_customer(CustomerUpsert::new(
            "cust-b-1",
            "stripe",
            "cus_cust_b",
            at(0),
        ))
        .await
        .unwrap();
    assert_eq!(unlinked.user_id, None);
    let linked = store
        .upsert_customer(
            CustomerUpsert::new("cust-b-2", "stripe", "cus_cust_b", at(1)).with_user("u-b1"),
        )
        .await
        .unwrap();
    assert_eq!(linked.user_id.as_deref(), Some("u-b1"), "first link is set");
    let relinked = store
        .upsert_customer(
            CustomerUpsert::new("cust-b-3", "stripe", "cus_cust_b", at(2))
                .with_user("u-b2")
                .with_email("new@x.test"),
        )
        .await
        .unwrap();
    assert_eq!(
        relinked.user_id.as_deref(),
        Some("u-b1"),
        "link is never replaced"
    );
    assert_eq!(
        relinked.email.as_deref(),
        Some("new@x.test"),
        "email is replaced"
    );
    assert_eq!(relinked.id, "cust-b-1");
}

/// Lookups by local id, user id and provider id agree.
pub async fn customer_lookups(store: &dyn BillingStore) {
    let row = store
        .upsert_customer(
            CustomerUpsert::new("cust-c-1", "stripe", "cus_cust_c", at(0)).with_user("u-c"),
        )
        .await
        .unwrap();
    assert_eq!(
        store.customer_by_id(&"cust-c-1".into()).await.unwrap(),
        Some(row.clone())
    );
    assert_eq!(
        store.customer_by_user("u-c").await.unwrap(),
        Some(row.clone())
    );
    assert_eq!(
        store
            .customer_by_provider_id(&ProviderId::new("cus_cust_c"))
            .await
            .unwrap(),
        Some(row)
    );
    assert_eq!(
        store.customer_by_id(&"cust-c-none".into()).await.unwrap(),
        None
    );
    assert_eq!(store.customer_by_user("u-c-none").await.unwrap(), None);
    assert_eq!(
        store
            .customer_by_provider_id(&ProviderId::new("cus_cust_c_none"))
            .await
            .unwrap(),
        None
    );
}

// ── Subscriptions ───────────────────────────────────────────────────────

/// A newer event applies; an older one is stale and returns the stored row.
pub async fn subscription_newer_wins_older_stale(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-a", None).await;
    let first = store
        .upsert_subscription(sub_upsert(
            "sub-a",
            &customer,
            "k",
            SubscriptionStatus::Trialing,
            100,
        ))
        .await
        .unwrap();
    assert!(first.is_applied());
    let first = first.into_inner();
    assert_eq!(first.id, "sub-a-sub-k-100");
    assert_eq!(first.status, SubscriptionStatus::Trialing);
    assert_eq!(first.last_event_at, at(100));
    assert_eq!(first.current_period_end, Some(at(100 + 86_400)));
    assert_eq!(first.created_at, at(1000));

    let mut newer = sub_upsert("sub-a", &customer, "k", SubscriptionStatus::Active, 200);
    newer.quantity = 3;
    newer.cancel_at_period_end = true;
    newer.now = at(2000);
    let newer = store.upsert_subscription(newer).await.unwrap();
    assert!(newer.is_applied());
    let newer = newer.into_inner();
    assert_eq!(newer.id, "sub-a-sub-k-100", "the local id is stable");
    assert_eq!(newer.status, SubscriptionStatus::Active);
    assert_eq!(newer.quantity, 3);
    assert!(newer.cancel_at_period_end);
    assert_eq!(newer.last_event_at, at(200));
    assert_eq!(newer.created_at, at(1000));
    assert_eq!(newer.updated_at, at(2000));

    let late = store
        .upsert_subscription(sub_upsert(
            "sub-a",
            &customer,
            "k",
            SubscriptionStatus::PastDue,
            150,
        ))
        .await
        .unwrap();
    assert!(!late.is_applied());
    assert_eq!(late.into_inner(), newer, "stale returns the stored row");
    assert_eq!(
        store
            .subscription_by_id(&"sub-a-sub-k-100".into())
            .await
            .unwrap(),
        Some(newer.clone())
    );
    assert_eq!(
        store
            .subscription_by_provider_id(&ProviderId::new("sub_sub-a_k"))
            .await
            .unwrap(),
        Some(newer)
    );
    assert!(
        store
            .subscription_by_id(&"sub-a-sub-k-150".into())
            .await
            .unwrap()
            .is_none()
    );
}

/// A write read from the provider settles a same-instant tie in either
/// direction, keeps the stored instant, and is still refused by a terminal
/// status and by an older instant.
pub async fn subscription_authoritative_settles_a_same_instant_tie(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-auth", None).await;
    store
        .upsert_subscription(sub_upsert(
            "sub-auth",
            &customer,
            "k",
            SubscriptionStatus::PastDue,
            100,
        ))
        .await
        .unwrap();
    // Ranked, Active (3) loses to PastDue (4) at the same instant.
    let ranked = store
        .upsert_subscription(sub_upsert(
            "sub-auth",
            &customer,
            "k",
            SubscriptionStatus::Active,
            100,
        ))
        .await
        .unwrap();
    assert!(!ranked.is_applied());
    // Authoritative, it wins, and the stored instant stays the provider's.
    let live = store
        .upsert_subscription(
            sub_upsert("sub-auth", &customer, "k", SubscriptionStatus::Active, 100)
                .with_authoritative(),
        )
        .await
        .unwrap();
    assert!(live.is_applied());
    let row = live.into_inner();
    assert_eq!(row.status, SubscriptionStatus::Active);
    assert_eq!(row.last_event_at, at(100));
    // And downward: Paused (1) over Active (3).
    let paused = store
        .upsert_subscription(
            sub_upsert("sub-auth", &customer, "k", SubscriptionStatus::Paused, 100)
                .with_authoritative(),
        )
        .await
        .unwrap();
    assert!(paused.is_applied());
    // The same status with other fields still applies: the lookup is the
    // truth, not a redelivery of what is stored.
    let resized = store
        .upsert_subscription(
            sub_upsert("sub-auth", &customer, "k", SubscriptionStatus::Paused, 100)
                .with_quantity(7)
                .with_authoritative(),
        )
        .await
        .unwrap();
    assert!(resized.is_applied());
    assert_eq!(resized.into_inner().quantity, 7);
    // Not back in time.
    let older = store
        .upsert_subscription(
            sub_upsert("sub-auth", &customer, "k", SubscriptionStatus::Active, 99)
                .with_authoritative(),
        )
        .await
        .unwrap();
    assert!(!older.is_applied());
    // A terminal status is never left, authoritative or not.
    store
        .upsert_subscription(sub_upsert(
            "sub-auth",
            &customer,
            "k",
            SubscriptionStatus::Canceled,
            100,
        ))
        .await
        .unwrap();
    let after_terminal = store
        .upsert_subscription(
            sub_upsert("sub-auth", &customer, "k", SubscriptionStatus::Active, 100)
                .with_authoritative(),
        )
        .await
        .unwrap();
    assert!(!after_terminal.is_applied());
}

/// With the tie check on, a same-instant write of a different live status is
/// reported, not ranked, and nothing is written. Other cases keep the
/// existing rules.
pub async fn subscription_tie_check_reports_a_same_instant_tie(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-tie", None).await;
    let tied =
        |status, occurred| sub_upsert("sub-tie", &customer, "k", status, occurred).with_tie_check();
    // A new subscription is never a tie.
    let first = store
        .upsert_subscription(tied(SubscriptionStatus::Active, 100))
        .await
        .unwrap();
    assert!(first.is_applied());
    // Same status, same instant: a redelivery.
    let again = store
        .upsert_subscription(tied(SubscriptionStatus::Active, 100))
        .await
        .unwrap();
    assert!(again.is_unchanged());
    // Different status, same instant, either rank direction: a tie.
    for status in [SubscriptionStatus::PastDue, SubscriptionStatus::Paused] {
        let tie = store.upsert_subscription(tied(status, 100)).await.unwrap();
        assert!(tie.is_tie(), "{status:?}");
        assert_eq!(tie.into_inner().status, SubscriptionStatus::Active);
    }
    // Without the check, the old ranking still applies.
    let ranked = store
        .upsert_subscription(sub_upsert(
            "sub-tie",
            &customer,
            "k",
            SubscriptionStatus::PastDue,
            100,
        ))
        .await
        .unwrap();
    assert!(ranked.is_applied());
    // An authoritative write is never a tie.
    let live = store
        .upsert_subscription(tied(SubscriptionStatus::Active, 100).with_authoritative())
        .await
        .unwrap();
    assert!(live.is_applied());
    // Other instants order as before.
    let newer = store
        .upsert_subscription(tied(SubscriptionStatus::PastDue, 101))
        .await
        .unwrap();
    assert!(newer.is_applied());
    let older = store
        .upsert_subscription(tied(SubscriptionStatus::Active, 100))
        .await
        .unwrap();
    assert!(!older.is_applied() && !older.is_tie());
    // A terminal status on either side is final, not a tie.
    let canceled = store
        .upsert_subscription(tied(SubscriptionStatus::Canceled, 101))
        .await
        .unwrap();
    assert!(canceled.is_applied());
    let after = store
        .upsert_subscription(tied(SubscriptionStatus::Active, 101))
        .await
        .unwrap();
    assert!(!after.is_applied() && !after.is_tie());
}

/// Concurrent same-instant writers with different statuses. Exactly one write
/// is applied and the others return `Tie`. No call returns an error. The
/// memory store is mutex-atomic, so it checks the contract only. The database
/// runs check the race.
pub async fn subscription_concurrent_ties_are_reported_once(
    store: std::sync::Arc<dyn BillingStore>,
) {
    let customer = seed_customer(store.as_ref(), "sub-race", None).await;
    // Round 0 writes a new subscription. Round 1 writes to an existing
    // subscription, one second later.
    for round in 0..2_i64 {
        for n in 0..8_i64 {
            let key = format!("{round}-{n}");
            let base = 100 + round * 10;
            if round == 1 {
                store
                    .upsert_subscription(sub_upsert(
                        "sub-race",
                        &customer,
                        &key,
                        SubscriptionStatus::Trialing,
                        base - 1,
                    ))
                    .await
                    .unwrap();
            }
            let write = |status| {
                let store = store.clone();
                let upsert = sub_upsert("sub-race", &customer, &key, status, base).with_tie_check();
                tokio::spawn(async move { store.upsert_subscription(upsert).await })
            };
            let tasks = [
                SubscriptionStatus::Active,
                SubscriptionStatus::PastDue,
                SubscriptionStatus::Paused,
                SubscriptionStatus::Trialing,
            ]
            .map(write);
            let mut writes = Vec::new();
            for task in tasks {
                writes.push(task.await.unwrap().unwrap());
            }
            let applied = writes.iter().filter(|w| w.is_applied()).count();
            let ties = writes.iter().filter(|w| w.is_tie()).count();
            assert_eq!((applied, ties), (1, 3), "round {round} run {n}: {writes:?}");
        }
    }
}

/// Writers in one burst of the concurrency properties. More than a small
/// pool holds, so writers also queue for a connection.
const BURST: usize = 8;

/// Run `write(n)` for each `n` of one burst at once. Every call must succeed.
async fn burst<F, T>(what: &str, write: impl Fn(usize) -> F) -> Vec<T>
where
    F: Future<Output = Result<T, BillingError>> + Send + 'static,
    T: Send + 'static,
{
    let tasks: Vec<_> = (0..BURST).map(|n| tokio::spawn(write(n))).collect();
    let mut done = Vec::new();
    let mut errors = Vec::new();
    for task in tasks {
        match task.await.unwrap() {
            Ok(value) => done.push(value),
            Err(err) => errors.push(err.to_string()),
        }
    }
    assert!(errors.is_empty(), "{what}: {errors:?}");
    done
}

/// Concurrent writes to different rows all succeed. No two calls of a burst
/// touch the same row, so a failure is a lock error of the store.
pub async fn concurrent_writes_to_distinct_rows_succeed(store: std::sync::Arc<dyn BillingStore>) {
    // Each round is a new race, on new rows.
    for round in 0..5 {
        let prefix = move |n: usize| format!("burst-{round}-{n}");
        let cust = move |n: usize| format!("{}-cust", prefix(n));

        let s = store.clone();
        burst("upsert_customer", move |n| {
            let s = s.clone();
            async move {
                let provider_id = format!("cus_{}", prefix(n));
                s.upsert_customer(CustomerUpsert::new(cust(n), "stripe", provider_id, at(0)))
                    .await
            }
        })
        .await;

        let s = store.clone();
        burst("relink_customer", move |n| {
            let s = s.clone();
            async move {
                s.relink_customer(&cust(n).into(), format!("user-{}", prefix(n)), at(1))
                    .await
            }
        })
        .await;

        let s = store.clone();
        burst("upsert_invoice", move |n| {
            let s = s.clone();
            async move {
                let mut invoice =
                    invoice_upsert(&prefix(n), &cust(n), "k", InvoiceStatus::Open, 100);
                invoice.provider_subscription_id = Some(format!("sub_{}_k", prefix(n)).into());
                s.upsert_invoice(invoice).await
            }
        })
        .await;

        let s = store.clone();
        burst("upsert_subscription", move |n| {
            let s = s.clone();
            async move {
                let active = SubscriptionStatus::Active;
                s.upsert_subscription(sub_upsert(&prefix(n), &cust(n), "k", active, 100))
                    .await
            }
        })
        .await;

        let s = store.clone();
        burst("link_subscription", move |n| {
            let s = s.clone();
            async move {
                let provider_id = ProviderId::new(format!("sub_{}_k", prefix(n)));
                let id = format!("{}-sub-k-100", prefix(n)).into();
                s.link_subscription(&provider_id, &id, at(101)).await
            }
        })
        .await;

        let s = store.clone();
        burst("upsert_dunning", move |n| {
            let s = s.clone();
            async move {
                let row = dunning(&prefix(n), "k-100", 1, 200, DunningState::Exhausted);
                s.upsert_dunning(row).await
            }
        })
        .await;

        for n in 0..BURST {
            let invoice = store
                .invoice_by_id(&format!("{}-inv-k-100", prefix(n)).into())
                .await
                .unwrap()
                .expect("invoice is stored");
            assert_eq!(
                invoice.subscription_id,
                Some(format!("{}-sub-k-100", prefix(n)).into())
            );
        }
    }
}

/// Concurrent checkouts of one user, each with a new provider customer. One
/// row is stored and every call returns it.
pub async fn concurrent_customers_of_one_user_converge(store: std::sync::Arc<dyn BillingStore>) {
    for round in 0..5 {
        let s = store.clone();
        let customers = burst("upsert_customer", move |n| {
            let s = s.clone();
            async move {
                let id = format!("one-user-{round}-{n}");
                let provider_id = format!("cus_{id}");
                let upsert = CustomerUpsert::new(id, "stripe", provider_id, at(0))
                    .with_user(format!("one-user-{round}"));
                s.upsert_customer(upsert).await
            }
        })
        .await;
        assert!(
            customers.iter().all(|c| c.id == customers[0].id),
            "{customers:?}"
        );
    }
}

/// At the same instant the higher rank wins; a lower rank is stale.
pub async fn subscription_same_instant_higher_rank_wins(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-b", None).await;
    store
        .upsert_subscription(sub_upsert(
            "sub-b",
            &customer,
            "k",
            SubscriptionStatus::Active,
            100,
        ))
        .await
        .unwrap();
    let lower = store
        .upsert_subscription(sub_upsert(
            "sub-b",
            &customer,
            "k",
            SubscriptionStatus::Trialing,
            100,
        ))
        .await
        .unwrap();
    assert!(!lower.is_applied());
    assert_eq!(lower.into_inner().status, SubscriptionStatus::Active);
    let higher = store
        .upsert_subscription(sub_upsert(
            "sub-b",
            &customer,
            "k",
            SubscriptionStatus::PastDue,
            100,
        ))
        .await
        .unwrap();
    assert!(higher.is_applied());
    assert_eq!(higher.into_inner().status, SubscriptionStatus::PastDue);
    let same = store
        .upsert_subscription(sub_upsert(
            "sub-b",
            &customer,
            "k",
            SubscriptionStatus::PastDue,
            100,
        ))
        .await
        .unwrap();
    assert!(!same.is_applied(), "same instant and same rank is stale");
}

/// A terminal status is never left, even by a newer event.
pub async fn subscription_terminal_never_left(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-c", None).await;
    store
        .upsert_subscription(sub_upsert(
            "sub-c",
            &customer,
            "k",
            SubscriptionStatus::Canceled,
            100,
        ))
        .await
        .unwrap();
    let revive = store
        .upsert_subscription(sub_upsert(
            "sub-c",
            &customer,
            "k",
            SubscriptionStatus::Active,
            500,
        ))
        .await
        .unwrap();
    assert!(!revive.is_applied());
    assert_eq!(revive.into_inner().status, SubscriptionStatus::Canceled);

    store
        .upsert_subscription(sub_upsert(
            "sub-c",
            &customer,
            "x",
            SubscriptionStatus::IncompleteExpired,
            100,
        ))
        .await
        .unwrap();
    let revive = store
        .upsert_subscription(sub_upsert(
            "sub-c",
            &customer,
            "x",
            SubscriptionStatus::Active,
            500,
        ))
        .await
        .unwrap();
    assert!(!revive.is_applied());
    assert_eq!(
        revive.into_inner().status,
        SubscriptionStatus::IncompleteExpired
    );
}

/// `subscriptions_for_customer` is newest `last_event_at` first and scoped
/// to the customer.
pub async fn subscriptions_for_customer_newest_first(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-d", None).await;
    let other = seed_customer(store, "sub-d-other", None).await;
    for (key, occurred) in [("old", 100), ("new", 300), ("mid", 200)] {
        store
            .upsert_subscription(sub_upsert(
                "sub-d",
                &customer,
                key,
                SubscriptionStatus::Active,
                occurred,
            ))
            .await
            .unwrap();
    }
    store
        .upsert_subscription(sub_upsert(
            "sub-d",
            &other,
            "theirs",
            SubscriptionStatus::Active,
            400,
        ))
        .await
        .unwrap();
    let rows = store
        .subscriptions_for_customer(&customer.into())
        .await
        .unwrap();
    let ids: Vec<&str> = rows.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "sub-d-sub-new-300",
            "sub-d-sub-mid-200",
            "sub-d-sub-old-100"
        ]
    );
    assert!(
        store
            .subscriptions_for_customer(&"sub-d-nobody".into())
            .await
            .unwrap()
            .is_empty()
    );
}

/// `set_subscription_status` has no ordering guard and keeps `last_event_at`.
pub async fn subscription_set_status(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-e", None).await;
    let row = store
        .upsert_subscription(sub_upsert(
            "sub-e",
            &customer,
            "k",
            SubscriptionStatus::PastDue,
            100,
        ))
        .await
        .unwrap()
        .into_inner();
    let updated = store
        .set_subscription_status(&row.id, SubscriptionStatus::Unpaid, at(3000))
        .await
        .unwrap()
        .expect("row exists");
    assert_eq!(updated.status, SubscriptionStatus::Unpaid);
    assert_eq!(updated.updated_at, at(3000));
    assert_eq!(
        updated.last_event_at,
        at(100),
        "a local decision is not an event"
    );
    assert_eq!(
        store.subscription_by_id(&row.id).await.unwrap(),
        Some(updated)
    );
    assert!(
        store
            .set_subscription_status(&"sub-e-missing".into(), SubscriptionStatus::Unpaid, at(1))
            .await
            .unwrap()
            .is_none()
    );
}

// ── Invoices ────────────────────────────────────────────────────────────

/// Guarded upsert; `subscription_id` is kept when the incoming one is `None`.
pub async fn invoice_guarded_upsert_keeps_subscription_id(store: &dyn BillingStore) {
    let customer = seed_customer(store, "inv-a", None).await;
    let mut first = invoice_upsert("inv-a", &customer, "k", InvoiceStatus::Open, 100);
    first.subscription_id = Some("inv-a-sub".into());
    first.next_payment_attempt = Some(at(900));
    let first = store.upsert_invoice(first).await.unwrap();
    assert!(first.is_applied());
    let first = first.into_inner();
    assert_eq!(first.id, "inv-a-inv-k-100");
    assert_eq!(first.subscription_id, Some("inv-a-sub".into()));
    assert_eq!(first.next_payment_attempt, Some(at(900)));
    assert_eq!(first.status, InvoiceStatus::Open);
    assert_eq!(first.attempt_count, 1);

    let mut paid = invoice_upsert("inv-a", &customer, "k", InvoiceStatus::Paid, 200);
    paid.amount_paid = Money::from_minor(1999, Currency::USD);
    paid.attempt_count = 2;
    paid.now = at(2000);
    let paid = store.upsert_invoice(paid).await.unwrap();
    assert!(paid.is_applied());
    let paid = paid.into_inner();
    assert_eq!(paid.id, first.id);
    assert_eq!(
        paid.subscription_id,
        Some("inv-a-sub".into()),
        "None keeps the link"
    );
    assert_eq!(
        paid.next_payment_attempt, None,
        "None clears a provider time"
    );
    assert_eq!(paid.amount_paid, Money::from_minor(1999, Currency::USD));
    assert_eq!(paid.attempt_count, 2);
    assert_eq!(paid.last_event_at, at(200));
    assert_eq!(paid.created_at, at(1000));
    assert_eq!(paid.updated_at, at(2000));

    let stale = store
        .upsert_invoice(invoice_upsert(
            "inv-a",
            &customer,
            "k",
            InvoiceStatus::Open,
            150,
        ))
        .await
        .unwrap();
    assert!(!stale.is_applied());
    assert_eq!(stale.into_inner(), paid);

    let same_instant_higher = store
        .upsert_invoice(invoice_upsert(
            "inv-a",
            &customer,
            "j",
            InvoiceStatus::Open,
            100,
        ))
        .await
        .unwrap();
    assert!(same_instant_higher.is_applied());
    let w = store
        .upsert_invoice(invoice_upsert(
            "inv-a",
            &customer,
            "j",
            InvoiceStatus::Paid,
            100,
        ))
        .await
        .unwrap();
    assert!(w.is_applied(), "same instant, higher rank");
    let w = store
        .upsert_invoice(invoice_upsert(
            "inv-a",
            &customer,
            "j",
            InvoiceStatus::Void,
            100,
        ))
        .await
        .unwrap();
    assert!(!w.is_applied(), "same instant, lower rank");

    assert_eq!(
        store.invoice_by_id(&paid.id).await.unwrap(),
        Some(paid.clone())
    );
    assert_eq!(
        store
            .invoice_by_provider_id(&ProviderId::new("in_inv-a_k"))
            .await
            .unwrap(),
        Some(paid)
    );
    assert!(
        store
            .invoice_by_id(&"inv-a-missing".into())
            .await
            .unwrap()
            .is_none()
    );
}

/// Money round-trips exactly: a zero-exponent currency and a negative amount.
pub async fn invoice_money_round_trip(store: &dyn BillingStore) {
    let customer = seed_customer(store, "inv-b", None).await;
    let mut yen = invoice_upsert("inv-b", &customer, "jpy", InvoiceStatus::Paid, 100);
    yen.amount_due = Money::from_minor(500, Currency::JPY);
    yen.amount_paid = Money::from_minor(500, Currency::JPY);
    store.upsert_invoice(yen).await.unwrap();
    let yen = store
        .invoice_by_id(&"inv-b-inv-jpy-100".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(yen.amount_due, Money::from_minor(500, Currency::JPY));
    assert_eq!(yen.amount_paid, Money::from_minor(500, Currency::JPY));
    assert_eq!(yen.amount_due.currency().exponent(), 0);

    let mut credit = invoice_upsert("inv-b", &customer, "neg", InvoiceStatus::Paid, 100);
    credit.amount_due = Money::from_minor(-250, Currency::EUR);
    credit.amount_paid = Money::from_minor(0, Currency::EUR);
    store.upsert_invoice(credit).await.unwrap();
    let credit = store
        .invoice_by_id(&"inv-b-inv-neg-100".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(credit.amount_due, Money::from_minor(-250, Currency::EUR));
    assert_eq!(credit.amount_paid, Money::zero(Currency::EUR));
}

// ── Dunning ─────────────────────────────────────────────────────────────

/// Upsert inserts, then replaces the whole row.
pub async fn dunning_upsert_replaces(store: &dyn BillingStore) {
    store
        .upsert_dunning(dunning("dun-a", "k", 1, 10, DunningState::Pending))
        .await
        .unwrap();
    let row = store
        .dunning_by_invoice(&"dun-a-inv-k".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row, dunning("dun-a", "k", 1, 10, DunningState::Pending));

    let mut replaced = dunning("dun-a", "k", 2, 40, DunningState::Pending);
    replaced.subscription_id = Some("dun-a-sub".into());
    replaced.updated_at = at(11);
    store.upsert_dunning(replaced.clone()).await.unwrap();
    assert_eq!(
        store
            .dunning_by_invoice(&"dun-a-inv-k".into())
            .await
            .unwrap(),
        Some(replaced)
    );
    assert!(
        store
            .dunning_by_invoice(&"dun-a-missing".into())
            .await
            .unwrap()
            .is_none()
    );
}

/// The claim is a compare-and-set on `(state = pending, attempt)`.
pub async fn dunning_claim_is_compare_and_set(store: &dyn BillingStore) {
    store
        .upsert_dunning(dunning("dun-b", "k", 1, 10, DunningState::Pending))
        .await
        .unwrap();
    assert!(
        !store
            .claim_dunning_attempt(&"dun-b-inv-k".into(), 2, at(1))
            .await
            .unwrap(),
        "wrong attempt"
    );
    assert!(
        !store
            .claim_dunning_attempt(&"dun-b-missing".into(), 1, at(1))
            .await
            .unwrap(),
        "no row"
    );
    assert!(
        store
            .claim_dunning_attempt(&"dun-b-inv-k".into(), 1, at(1))
            .await
            .unwrap()
    );
    let row = store
        .dunning_by_invoice(&"dun-b-inv-k".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, DunningState::Running);
    assert_eq!(row.updated_at, at(1));
    assert!(
        !store
            .claim_dunning_attempt(&"dun-b-inv-k".into(), 1, at(2))
            .await
            .unwrap(),
        "second claim loses"
    );

    store
        .upsert_dunning(dunning("dun-b", "r", 1, 10, DunningState::Recovered))
        .await
        .unwrap();
    assert!(
        !store
            .claim_dunning_attempt(&"dun-b-inv-r".into(), 1, at(1))
            .await
            .unwrap(),
        "non-pending"
    );
}

/// `open_dunning` returns pending and running rows by `next_attempt_at`.
pub async fn open_dunning_ordered_and_filtered(store: &dyn BillingStore) {
    store
        .upsert_dunning(dunning("dun-c", "late", 1, 300, DunningState::Pending))
        .await
        .unwrap();
    store
        .upsert_dunning(dunning("dun-c", "early", 1, 100, DunningState::Running))
        .await
        .unwrap();
    store
        .upsert_dunning(dunning("dun-c", "mid", 1, 200, DunningState::Pending))
        .await
        .unwrap();
    store
        .upsert_dunning(dunning(
            "dun-c",
            "recovered",
            1,
            50,
            DunningState::Recovered,
        ))
        .await
        .unwrap();
    store
        .upsert_dunning(dunning(
            "dun-c",
            "exhausted",
            1,
            60,
            DunningState::Exhausted,
        ))
        .await
        .unwrap();
    store
        .upsert_dunning(dunning("dun-c", "canceled", 1, 70, DunningState::Canceled))
        .await
        .unwrap();
    let open: Vec<String> = store
        .open_dunning()
        .await
        .unwrap()
        .into_iter()
        .filter(|d| d.invoice_id.as_str().starts_with("dun-c-"))
        .map(|d| d.invoice_id.into_string())
        .collect();
    assert_eq!(open, ["dun-c-inv-early", "dun-c-inv-mid", "dun-c-inv-late"]);
}

/// `open_dunning_for_subscription` returns only `sub-e-1`'s own open rows,
/// ordered the same way `open_dunning` is, and excludes: a different
/// subscription's open row, this subscription's own closed rows, and a row
/// with no subscription link at all (`subscription_id IS NULL` must never
/// match any `subscription_id = ...` lookup).
pub async fn open_dunning_for_subscription_is_scoped_and_filtered(store: &dyn BillingStore) {
    store
        .upsert_dunning(
            dunning("dun-e", "late", 1, 300, DunningState::Pending).with_subscription("sub-e-1"),
        )
        .await
        .unwrap();
    store
        .upsert_dunning(
            dunning("dun-e", "early", 1, 100, DunningState::Running).with_subscription("sub-e-1"),
        )
        .await
        .unwrap();
    store
        .upsert_dunning(
            dunning("dun-e", "mid", 1, 200, DunningState::Pending).with_subscription("sub-e-1"),
        )
        .await
        .unwrap();
    // Closed rows on the SAME subscription must not appear.
    store
        .upsert_dunning(
            dunning("dun-e", "recovered", 1, 50, DunningState::Recovered)
                .with_subscription("sub-e-1"),
        )
        .await
        .unwrap();
    // An open row on a DIFFERENT subscription must not appear.
    store
        .upsert_dunning(
            dunning("dun-e", "other-sub", 1, 150, DunningState::Pending)
                .with_subscription("sub-e-2"),
        )
        .await
        .unwrap();
    // An open row with no subscription link at all must not appear.
    store
        .upsert_dunning(dunning("dun-e", "unlinked", 1, 175, DunningState::Pending))
        .await
        .unwrap();

    let open: Vec<String> = store
        .open_dunning_for_subscription(&"sub-e-1".into())
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.invoice_id.into_string())
        .collect();
    assert_eq!(open, ["dun-e-inv-early", "dun-e-inv-mid", "dun-e-inv-late"]);

    let other: Vec<String> = store
        .open_dunning_for_subscription(&"sub-e-2".into())
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.invoice_id.into_string())
        .collect();
    assert_eq!(other, ["dun-e-inv-other-sub"]);

    assert!(
        store
            .open_dunning_for_subscription(&"sub-e-does-not-exist".into())
            .await
            .unwrap()
            .is_empty()
    );
}

/// An invoice keeps the provider subscription id. Linking a subscription
/// adopts its unlinked invoices and open dunning rows, and nothing else.
pub async fn link_subscription_adopts_pending_invoices_and_dunning(store: &dyn BillingStore) {
    let customer = seed_customer(store, "adopt", None).await;
    let sub = ProviderId::new("sub_adopt");
    let orphan = store
        .upsert_invoice(
            invoice_upsert("adopt", &customer, "orphan", InvoiceStatus::Open, 100)
                .with_provider_subscription(sub.clone()),
        )
        .await
        .unwrap()
        .into_inner();
    assert_eq!(orphan.provider_subscription_id.as_ref(), Some(&sub));
    assert_eq!(orphan.subscription_id, None);
    let closed = store
        .upsert_invoice(
            invoice_upsert("adopt", &customer, "closed", InvoiceStatus::Open, 100)
                .with_provider_subscription(sub.clone()),
        )
        .await
        .unwrap()
        .into_inner();
    for (invoice, state) in [
        (&orphan, DunningState::Pending),
        (&closed, DunningState::Recovered),
    ] {
        store
            .upsert_dunning(DunningAttempt::new(
                invoice.id.clone(),
                customer.clone(),
                1,
                at(300),
                state,
                at(0),
            ))
            .await
            .unwrap();
    }
    let other = store
        .upsert_invoice(
            invoice_upsert("adopt", &customer, "other", InvoiceStatus::Open, 100)
                .with_provider_subscription("sub_adopt_other"),
        )
        .await
        .unwrap()
        .into_inner();
    let linked = store
        .upsert_invoice(
            invoice_upsert("adopt", &customer, "linked", InvoiceStatus::Open, 100)
                .with_provider_subscription(sub.clone())
                .with_subscription("adopt-sub-first"),
        )
        .await
        .unwrap()
        .into_inner();

    store
        .link_subscription(&sub, &"adopt-sub".into(), at(2000))
        .await
        .unwrap();

    let by_id =
        |id: InvoiceId| async move { store.invoice_by_id(&id).await.unwrap().expect("invoice") };
    assert_eq!(
        by_id(orphan.id.clone()).await.subscription_id,
        Some("adopt-sub".into())
    );
    assert_eq!(by_id(other.id).await.subscription_id, None);
    assert_eq!(
        by_id(linked.id).await.subscription_id,
        Some("adopt-sub-first".into()),
        "an existing link is kept"
    );
    let row = store.dunning_by_invoice(&orphan.id).await.unwrap().unwrap();
    assert_eq!(row.subscription_id, Some("adopt-sub".into()));
    assert_eq!(row.updated_at, at(2000));
    let closed = store.dunning_by_invoice(&closed.id).await.unwrap().unwrap();
    assert_eq!(closed.subscription_id, None, "a settled row is left alone");
    // Idempotent.
    store
        .link_subscription(&sub, &"adopt-sub".into(), at(3000))
        .await
        .unwrap();
}

/// A settle built before a link was added keeps the stored link.
pub async fn settle_dunning_keeps_a_concurrent_link(store: &dyn BillingStore) {
    store
        .upsert_dunning(
            dunning("settle-link", "k", 1, 100, DunningState::Running)
                .with_subscription("settle-link-sub"),
        )
        .await
        .unwrap();
    let stale = dunning("settle-link", "k", 1, 100, DunningState::Exhausted);
    assert_eq!(stale.subscription_id, None);
    assert!(
        store
            .settle_dunning(
                &"settle-link-inv-k".into(),
                1,
                &[DunningState::Running],
                stale
            )
            .await
            .unwrap()
    );
    let row = store
        .dunning_by_invoice(&"settle-link-inv-k".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, DunningState::Exhausted);
    assert_eq!(row.subscription_id, Some("settle-link-sub".into()));
}

/// An invoice linked before its dunning row was opened still gets the row
/// linked.
pub async fn link_subscription_adopts_dunning_opened_after_the_link(store: &dyn BillingStore) {
    let customer = seed_customer(store, "late", None).await;
    let sub = ProviderId::new("sub_late");
    let late = store
        .upsert_invoice(
            invoice_upsert("late", &customer, "k", InvoiceStatus::Open, 100)
                .with_provider_subscription(sub.clone())
                .with_subscription("late-sub"),
        )
        .await
        .unwrap()
        .into_inner();
    store
        .upsert_dunning(DunningAttempt::new(
            late.id.clone(),
            customer.clone(),
            1,
            at(300),
            DunningState::Pending,
            at(0),
        ))
        .await
        .unwrap();
    store
        .link_subscription(&sub, &"late-sub".into(), at(2000))
        .await
        .unwrap();
    let row = store.dunning_by_invoice(&late.id).await.unwrap().unwrap();
    assert_eq!(row.subscription_id, Some("late-sub".into()));
}

// ── Fix round 2 properties ──────────────────────────────────────────────

/// One customer row per user: a second provider customer for a linked user
/// returns the linked row unchanged.
pub async fn customer_one_row_per_user(store: &dyn BillingStore) {
    let first = store
        .upsert_customer(
            CustomerUpsert::new("cust-d-1", "stripe", "cus_cust_d1", at(0)).with_user("u-d"),
        )
        .await
        .unwrap();
    assert_eq!(first.id, "cust-d-1");
    // A concurrent checkout created another provider customer for the user.
    let second = store
        .upsert_customer(
            CustomerUpsert::new("cust-d-2", "stripe", "cus_cust_d2", at(1)).with_user("u-d"),
        )
        .await
        .unwrap();
    assert_eq!(second, first, "the linked row wins unchanged");
    assert!(
        store
            .customer_by_provider_id(&ProviderId::new("cus_cust_d2"))
            .await
            .unwrap()
            .is_none(),
        "the orphan provider customer is not mirrored"
    );
    assert!(
        store
            .customer_by_id(&"cust-d-2".into())
            .await
            .unwrap()
            .is_none()
    );
    // Linking an unlinked row to an already linked user keeps one row too.
    store
        .upsert_customer(CustomerUpsert::new(
            "cust-d-3",
            "stripe",
            "cus_cust_d3",
            at(2),
        ))
        .await
        .unwrap();
    let third = store
        .upsert_customer(
            CustomerUpsert::new("cust-d-4", "stripe", "cus_cust_d3", at(3)).with_user("u-d"),
        )
        .await
        .unwrap();
    assert_eq!(third, first);
    let unlinked = store
        .customer_by_id(&"cust-d-3".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unlinked.user_id, None);
    assert_eq!(store.customer_by_user("u-d").await.unwrap(), Some(first));
}

/// `relink_customer` overwrites an existing link — the one operation
/// `upsert_customer` deliberately refuses (`customer_one_row_per_user`
/// above).
pub async fn customer_relink_overwrites_existing_link(store: &dyn BillingStore) {
    let customer = store
        .upsert_customer(
            CustomerUpsert::new("cust-relink-1", "stripe", "cus_relink_1", at(0))
                .with_user("legacy-7"),
        )
        .await
        .unwrap();
    assert_eq!(customer.user_id.as_deref(), Some("legacy-7"));

    let relinked = store
        .relink_customer(
            &"cust-relink-1".into(),
            "tenant-scoped-7".to_string(),
            at(1),
        )
        .await
        .unwrap()
        .expect("customer exists");
    assert_eq!(relinked.user_id.as_deref(), Some("tenant-scoped-7"));
    assert_eq!(relinked.updated_at, at(1));

    // The store agrees: old id is gone, new id resolves.
    assert_eq!(store.customer_by_user("legacy-7").await.unwrap(), None);
    assert_eq!(
        store.customer_by_user("tenant-scoped-7").await.unwrap(),
        Some(relinked)
    );
}

/// Relinking a customer that does not exist is `Ok(None)`, not an error.
pub async fn customer_relink_missing_customer_is_none(store: &dyn BillingStore) {
    let result = store
        .relink_customer(&"cust-relink-missing".into(), "someone".to_string(), at(0))
        .await
        .unwrap();
    assert_eq!(result, None);
}

/// Existence is checked before the conflict scan: relinking a missing `id`
/// is `Ok(None)` even when the target `user_id` is already claimed by a
/// different, existing customer — a missing row is not a conflict.
pub async fn customer_relink_missing_customer_is_none_even_with_a_conflicting_target(
    store: &dyn BillingStore,
) {
    store
        .upsert_customer(
            CustomerUpsert::new("cust-relink-3a", "stripe", "cus_relink_3a", at(0))
                .with_user("taken"),
        )
        .await
        .unwrap();

    let result = store
        .relink_customer(&"cust-relink-missing-2".into(), "taken".to_string(), at(1))
        .await
        .unwrap();
    assert_eq!(
        result, None,
        "a missing customer id is Ok(None), not a Conflict, regardless of \
         whether some other existing customer already holds the target user_id"
    );
}

/// Relinking onto a `user_id` another customer already holds is a conflict,
/// not a silent double-link — the same partial-unique constraint
/// `upsert_customer` observes (`customer_one_row_per_user`), now enforced on
/// the write path that is allowed to overwrite a link.
pub async fn customer_relink_conflicts_with_existing_target(store: &dyn BillingStore) {
    store
        .upsert_customer(
            CustomerUpsert::new("cust-relink-2a", "stripe", "cus_relink_2a", at(0))
                .with_user("already-claimed"),
        )
        .await
        .unwrap();
    store
        .upsert_customer(CustomerUpsert::new(
            "cust-relink-2b",
            "stripe",
            "cus_relink_2b",
            at(1),
        ))
        .await
        .unwrap();

    let err = store
        .relink_customer(
            &"cust-relink-2b".into(),
            "already-claimed".to_string(),
            at(2),
        )
        .await
        .expect_err("target user_id is already linked to a different customer");
    assert!(
        matches!(err, autumn_billing::BillingError::Conflict(_)),
        "expected Conflict, got {err:?}"
    );
    // Nothing changed.
    let unchanged = store
        .customer_by_id(&"cust-relink-2b".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.user_id, None);
}

/// The same event again (same instant, same status) is `Unchanged`, also
/// for a terminal row.
pub async fn subscription_unchanged_redelivery(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-f", None).await;
    let first = store
        .upsert_subscription(sub_upsert(
            "sub-f",
            &customer,
            "k",
            SubscriptionStatus::Active,
            100,
        ))
        .await
        .unwrap()
        .into_inner();
    let mut again = sub_upsert("sub-f", &customer, "k", SubscriptionStatus::Active, 100);
    again.quantity = 9;
    again.now = at(2000);
    let again = store.upsert_subscription(again).await.unwrap();
    assert!(again.is_unchanged());
    assert!(!again.is_applied());
    assert_eq!(again.into_inner(), first, "nothing was written");

    store
        .upsert_subscription(sub_upsert(
            "sub-f",
            &customer,
            "k",
            SubscriptionStatus::Canceled,
            200,
        ))
        .await
        .unwrap();
    let canceled_again = store
        .upsert_subscription(sub_upsert(
            "sub-f",
            &customer,
            "k",
            SubscriptionStatus::Canceled,
            200,
        ))
        .await
        .unwrap();
    assert!(canceled_again.is_unchanged(), "terminal redelivery");
    let older = store
        .upsert_subscription(sub_upsert(
            "sub-f",
            &customer,
            "k",
            SubscriptionStatus::Active,
            150,
        ))
        .await
        .unwrap();
    assert!(!older.is_unchanged());
    assert!(!older.is_applied());
}

/// A newer snapshot without price, plan or period end keeps the stored
/// values; the other fields are replaced.
pub async fn subscription_missing_fields_keep_stored_values(store: &dyn BillingStore) {
    let customer = seed_customer(store, "sub-g", None).await;
    store
        .upsert_subscription(sub_upsert(
            "sub-g",
            &customer,
            "k",
            SubscriptionStatus::Active,
            100,
        ))
        .await
        .unwrap();
    let bare = SubscriptionUpsert::new(
        "sub-g-sub-k-200",
        &customer,
        "sub_sub-g_k",
        SubscriptionStatus::PastDue,
        at(200),
        at(2000),
    )
    .with_quantity(4);
    let row = store.upsert_subscription(bare).await.unwrap();
    assert!(row.is_applied());
    let row = row.into_inner();
    assert_eq!(row.provider_price_id, Some(ProviderId::new("price_pro")));
    assert_eq!(row.plan_id, Some(PlanId::new("pro")));
    assert_eq!(row.current_period_end, Some(at(100 + 86_400)));
    assert_eq!(row.status, SubscriptionStatus::PastDue);
    assert_eq!(row.quantity, 4);
    assert_eq!(row.last_event_at, at(200));
    assert_eq!(
        store
            .subscription_by_id(&"sub-g-sub-k-100".into())
            .await
            .unwrap(),
        Some(row)
    );
}

/// The same invoice event again is `Unchanged`.
pub async fn invoice_unchanged_redelivery(store: &dyn BillingStore) {
    let customer = seed_customer(store, "inv-c", None).await;
    let first = store
        .upsert_invoice(invoice_upsert(
            "inv-c",
            &customer,
            "k",
            InvoiceStatus::Open,
            100,
        ))
        .await
        .unwrap()
        .into_inner();
    let mut again = invoice_upsert("inv-c", &customer, "k", InvoiceStatus::Open, 100);
    again.attempt_count = 7;
    again.now = at(2000);
    let again = store.upsert_invoice(again).await.unwrap();
    assert!(again.is_unchanged());
    assert_eq!(again.into_inner(), first, "nothing was written");
}

/// `settle_dunning` writes only from one of `from` at the expected attempt.
pub async fn settle_dunning_is_compare_and_set(store: &dyn BillingStore) {
    let missing = InvoiceId::new("dun-d-missing");
    let inv_k = InvoiceId::new("dun-d-inv-k");
    let inv_n = InvoiceId::new("dun-d-inv-n");
    let open = dunning("dun-d", "k", 1, 10, DunningState::Pending);
    store.upsert_dunning(open.clone()).await.unwrap();
    let mut closed = open.clone();
    closed.state = DunningState::Canceled;
    closed.updated_at = at(5);
    assert!(
        !store
            .settle_dunning(&inv_k, 1, &[DunningState::Running], closed.clone())
            .await
            .unwrap(),
        "wrong state"
    );
    assert!(
        !store
            .settle_dunning(
                &inv_k,
                2,
                &[DunningState::Pending, DunningState::Running],
                closed.clone()
            )
            .await
            .unwrap(),
        "wrong attempt"
    );
    assert!(
        !store
            .settle_dunning(&missing, 1, &[DunningState::Pending], closed.clone())
            .await
            .unwrap(),
        "no row"
    );
    assert_eq!(
        store.dunning_by_invoice(&inv_k).await.unwrap(),
        Some(open),
        "a refused settle writes nothing"
    );
    assert!(
        store
            .settle_dunning(
                &inv_k,
                1,
                &[DunningState::Pending, DunningState::Running],
                closed.clone()
            )
            .await
            .unwrap()
    );
    assert_eq!(
        store.dunning_by_invoice(&inv_k).await.unwrap(),
        Some(closed.clone())
    );
    let mut recovered = closed;
    recovered.state = DunningState::Recovered;
    assert!(
        !store
            .settle_dunning(
                &inv_k,
                1,
                &[DunningState::Pending, DunningState::Running],
                recovered
            )
            .await
            .unwrap(),
        "a settled row is not settled again"
    );
    // The written row may carry a new attempt number.
    let running = dunning("dun-d", "n", 1, 10, DunningState::Running);
    store.upsert_dunning(running).await.unwrap();
    let next = dunning("dun-d", "n", 2, 40, DunningState::Pending);
    assert!(
        store
            .settle_dunning(&inv_n, 1, &[DunningState::Running], next.clone())
            .await
            .unwrap()
    );
    assert_eq!(store.dunning_by_invoice(&inv_n).await.unwrap(), Some(next));
}

/// `prune_events` deletes applied rows older than `before` and keeps
/// in-flight claims and newer rows. Instants lie far before every other
/// property's, so the cutoff touches this property's rows only.
pub async fn prune_events_deletes_applied_rows_before(store: &dyn BillingStore) {
    let count_before = store.applied_event_count().await.unwrap();
    for id in ["prune-a-old", "prune-a-new", "prune-a-inflight"] {
        assert_eq!(
            store
                .claim_event(id, "k", at(-1_000_000), STALE)
                .await
                .unwrap(),
            EventClaim::Claimed
        );
    }
    store
        .finish_event("prune-a-old", at(-900_000))
        .await
        .unwrap();
    store.finish_event("prune-a-new", at(50)).await.unwrap();
    assert_eq!(store.prune_events(at(-800_000)).await.unwrap(), 1);
    assert_eq!(store.applied_event_count().await.unwrap(), count_before + 1);
    assert_eq!(
        store
            .claim_event("prune-a-old", "k", at(60), STALE)
            .await
            .unwrap(),
        EventClaim::Claimed,
        "a pruned id is a new event"
    );
    assert_eq!(
        store
            .claim_event("prune-a-new", "k", at(60), STALE)
            .await
            .unwrap(),
        EventClaim::Applied
    );
    // Re-claimed inside `STALE` of the claim, so only the prune could have
    // freed it.
    assert_eq!(
        store
            .claim_event("prune-a-inflight", "k", at(-999_999), STALE)
            .await
            .unwrap(),
        EventClaim::InFlight,
        "an in-flight claim is kept"
    );
    assert_eq!(store.prune_events(at(-800_000)).await.unwrap(), 0);
}

/// Run every property on one store.
pub async fn run_contract(store: &dyn BillingStore) {
    ledger_claim_finish_and_release(store).await;
    ledger_stale_claim_is_reclaimable(store).await;
    ledger_applied_count(store).await;
    customer_upsert_keyed_by_provider_id(store).await;
    customer_link_never_replaced_email_replaced(store).await;
    customer_lookups(store).await;
    subscription_newer_wins_older_stale(store).await;
    subscription_same_instant_higher_rank_wins(store).await;
    subscription_authoritative_settles_a_same_instant_tie(store).await;
    subscription_tie_check_reports_a_same_instant_tie(store).await;
    subscription_terminal_never_left(store).await;
    subscriptions_for_customer_newest_first(store).await;
    subscription_set_status(store).await;
    invoice_guarded_upsert_keeps_subscription_id(store).await;
    invoice_money_round_trip(store).await;
    dunning_upsert_replaces(store).await;
    dunning_claim_is_compare_and_set(store).await;
    open_dunning_ordered_and_filtered(store).await;
    open_dunning_for_subscription_is_scoped_and_filtered(store).await;
    customer_one_row_per_user(store).await;
    customer_relink_overwrites_existing_link(store).await;
    customer_relink_missing_customer_is_none(store).await;
    customer_relink_missing_customer_is_none_even_with_a_conflicting_target(store).await;
    customer_relink_conflicts_with_existing_target(store).await;
    subscription_unchanged_redelivery(store).await;
    subscription_missing_fields_keep_stored_values(store).await;
    invoice_unchanged_redelivery(store).await;
    link_subscription_adopts_pending_invoices_and_dunning(store).await;
    link_subscription_adopts_dunning_opened_after_the_link(store).await;
    settle_dunning_is_compare_and_set(store).await;
    settle_dunning_keeps_a_concurrent_link(store).await;
    prune_events_deletes_applied_rows_before(store).await;
}

/// The suite against `MemoryBillingStore`, one test per property.
mod memory {
    use super::*;

    macro_rules! memory_case {
        ($($name:ident),* $(,)?) => {$(
            #[tokio::test]
            async fn $name() {
                let store = MemoryBillingStore::new();
                super::$name(&store).await;
            }
        )*};
    }

    memory_case!(
        ledger_claim_finish_and_release,
        ledger_stale_claim_is_reclaimable,
        ledger_applied_count,
        customer_upsert_keyed_by_provider_id,
        customer_link_never_replaced_email_replaced,
        customer_lookups,
        subscription_newer_wins_older_stale,
        subscription_same_instant_higher_rank_wins,
        subscription_authoritative_settles_a_same_instant_tie,
        subscription_tie_check_reports_a_same_instant_tie,
        subscription_terminal_never_left,
        subscriptions_for_customer_newest_first,
        subscription_set_status,
        invoice_guarded_upsert_keeps_subscription_id,
        invoice_money_round_trip,
        dunning_upsert_replaces,
        dunning_claim_is_compare_and_set,
        open_dunning_ordered_and_filtered,
        open_dunning_for_subscription_is_scoped_and_filtered,
        customer_one_row_per_user,
        customer_relink_overwrites_existing_link,
        customer_relink_missing_customer_is_none,
        customer_relink_missing_customer_is_none_even_with_a_conflicting_target,
        customer_relink_conflicts_with_existing_target,
        subscription_unchanged_redelivery,
        subscription_missing_fields_keep_stored_values,
        invoice_unchanged_redelivery,
        link_subscription_adopts_pending_invoices_and_dunning,
        link_subscription_adopts_dunning_opened_after_the_link,
        settle_dunning_is_compare_and_set,
        settle_dunning_keeps_a_concurrent_link,
        prune_events_deletes_applied_rows_before,
    );

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_ties_are_reported_once() {
        let store = std::sync::Arc::new(MemoryBillingStore::new());
        super::subscription_concurrent_ties_are_reported_once(store).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_writes_to_distinct_rows_succeed() {
        let store = std::sync::Arc::new(MemoryBillingStore::new());
        super::concurrent_writes_to_distinct_rows_succeed(store).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_customers_of_one_user_converge() {
        let store = std::sync::Arc::new(MemoryBillingStore::new());
        super::concurrent_customers_of_one_user_converge(store).await;
    }

    #[tokio::test]
    async fn whole_suite_on_one_shared_store() {
        let store = MemoryBillingStore::new();
        run_contract(&store).await;
    }
}

/// A `BillingStore` implementor from before `relink_customer` existed —
/// every method except it, backed by `unimplemented!()` since the point is
/// only to prove this compiles and what the un-overridden default does.
/// Adding a required (non-defaulted) method to a `pub trait` is a breaking
/// change for every external implementor of it; `relink_customer` has a
/// default body specifically so this keeps compiling.
struct LegacyStoreWithoutRelink;

impl BillingStore for LegacyStoreWithoutRelink {
    fn claim_event<'a>(
        &'a self,
        _event_id: &'a str,
        _kind: &'a str,
        _now: Timestamp,
        _stale_after: Duration,
    ) -> autumn_billing::store::StoreFuture<'a, EventClaim> {
        unimplemented!()
    }
    fn finish_event<'a>(
        &'a self,
        _event_id: &'a str,
        _now: Timestamp,
    ) -> autumn_billing::store::StoreFuture<'a, ()> {
        unimplemented!()
    }
    fn release_event<'a>(
        &'a self,
        _event_id: &'a str,
    ) -> autumn_billing::store::StoreFuture<'a, ()> {
        unimplemented!()
    }
    fn applied_event_count(&self) -> autumn_billing::store::StoreFuture<'_, u64> {
        unimplemented!()
    }
    fn upsert_customer(
        &self,
        _upsert: CustomerUpsert,
    ) -> autumn_billing::store::StoreFuture<'_, autumn_billing::Customer> {
        unimplemented!()
    }
    fn customer_by_id<'a>(
        &'a self,
        _id: &'a CustomerId,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Customer>> {
        unimplemented!()
    }
    fn customer_by_user<'a>(
        &'a self,
        _user_id: &'a str,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Customer>> {
        unimplemented!()
    }
    fn customer_by_provider_id<'a>(
        &'a self,
        _provider_customer_id: &'a ProviderId,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Customer>> {
        unimplemented!()
    }
    // relink_customer: deliberately not overridden.
    fn upsert_subscription(
        &self,
        _upsert: SubscriptionUpsert,
    ) -> autumn_billing::store::StoreFuture<
        '_,
        autumn_billing::store::Write<autumn_billing::Subscription>,
    > {
        unimplemented!()
    }
    fn subscription_by_id<'a>(
        &'a self,
        _id: &'a SubscriptionId,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Subscription>> {
        unimplemented!()
    }
    fn subscription_by_provider_id<'a>(
        &'a self,
        _provider_subscription_id: &'a ProviderId,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Subscription>> {
        unimplemented!()
    }
    fn subscriptions_for_customer<'a>(
        &'a self,
        _customer_id: &'a CustomerId,
    ) -> autumn_billing::store::StoreFuture<'a, Vec<autumn_billing::Subscription>> {
        unimplemented!()
    }
    fn set_subscription_status<'a>(
        &'a self,
        _id: &'a SubscriptionId,
        _status: SubscriptionStatus,
        _now: Timestamp,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Subscription>> {
        unimplemented!()
    }
    fn upsert_invoice(
        &self,
        _upsert: InvoiceUpsert,
    ) -> autumn_billing::store::StoreFuture<'_, autumn_billing::store::Write<autumn_billing::Invoice>>
    {
        unimplemented!()
    }
    fn invoice_by_id<'a>(
        &'a self,
        _id: &'a InvoiceId,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Invoice>> {
        unimplemented!()
    }
    fn invoice_by_provider_id<'a>(
        &'a self,
        _provider_invoice_id: &'a ProviderId,
    ) -> autumn_billing::store::StoreFuture<'a, Option<autumn_billing::Invoice>> {
        unimplemented!()
    }
    fn upsert_dunning(
        &self,
        _attempt: DunningAttempt,
    ) -> autumn_billing::store::StoreFuture<'_, ()> {
        unimplemented!()
    }
    fn dunning_by_invoice<'a>(
        &'a self,
        _invoice_id: &'a InvoiceId,
    ) -> autumn_billing::store::StoreFuture<'a, Option<DunningAttempt>> {
        unimplemented!()
    }
    fn claim_dunning_attempt<'a>(
        &'a self,
        _invoice_id: &'a InvoiceId,
        _attempt: i64,
        _now: Timestamp,
    ) -> autumn_billing::store::StoreFuture<'a, bool> {
        unimplemented!()
    }
    fn open_dunning(&self) -> autumn_billing::store::StoreFuture<'_, Vec<DunningAttempt>> {
        unimplemented!()
    }
    fn open_dunning_for_subscription<'a>(
        &'a self,
        _subscription_id: &'a SubscriptionId,
    ) -> autumn_billing::store::StoreFuture<'a, Vec<DunningAttempt>> {
        unimplemented!()
    }
    fn settle_dunning<'a>(
        &'a self,
        _invoice_id: &'a InvoiceId,
        _expected_attempt: i64,
        _from: &'a [DunningState],
        _row: DunningAttempt,
    ) -> autumn_billing::store::StoreFuture<'a, bool> {
        unimplemented!()
    }
    fn prune_events(&self, _before: Timestamp) -> autumn_billing::store::StoreFuture<'_, u64> {
        unimplemented!()
    }
}

/// Adding `relink_customer` to `BillingStore` must not break a store
/// implemented before it existed: `LegacyStoreWithoutRelink` compiles
/// (proving the trait stayed source-compatible) and its un-overridden call
/// returns the documented `BillingError::Unsupported`, not a compile error
/// and not a silent no-op.
#[tokio::test]
async fn relink_customer_default_is_unsupported_for_a_store_that_predates_it() {
    let store = LegacyStoreWithoutRelink;
    let err = store
        .relink_customer(&"any".into(), "any".to_string(), at(0))
        .await
        .expect_err("the default implementation must not silently succeed");
    assert!(
        matches!(err, autumn_billing::BillingError::Unsupported(_)),
        "expected Unsupported, got {err:?}"
    );
}

/// The default `link_subscription` is a no-op, so an older store keeps
/// compiling and keeps working.
#[tokio::test]
async fn link_subscription_default_is_a_no_op_for_a_store_that_predates_it() {
    let store = LegacyStoreWithoutRelink;
    store
        .link_subscription(&ProviderId::new("sub"), &"local".into(), at(0))
        .await
        .expect("the default implementation succeeds");
}
