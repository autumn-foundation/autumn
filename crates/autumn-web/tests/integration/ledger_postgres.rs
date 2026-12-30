//! Postgres-tier proof of the bitemporal, tamper-evident record ledger
//! (issue #1699).
//!
//! **Requires Docker** to be running; picked up automatically by CI's
//! `--ignored` sweep over the consolidated `integration_tests` binary.
//!
//! `tests/sqlite_ledger.rs` is the golden end-to-end test and runs Docker-free on
//! every push. This file proves the *Postgres fork* of the same machinery — the
//! `Timestamptz` binds, the `COALESCE(tenant_id, '')` expression unique index,
//! and above all the `TEXT` snapshot column (a `JSONB` one would re-render
//! numbers through `numeric` and break the hash) — behaves identically:
//!
//! * every write appends a chained revision carrying both time axes;
//! * as-of reconstruction at a past transaction instant matches an oracle
//!   recorded live at that instant, byte for byte;
//! * `ledger_verify` accepts an intact chain and names the first broken link
//!   after an out-of-band `UPDATE`;
//! * the chain unique index refuses a duplicated sequence number.

#![cfg(feature = "db")]
#![allow(clippy::must_use_candidate, clippy::missing_const_for_fn)]
// The `f64` column makes the `#[model]` expansion (change tracking uses strict
// equality) trip clippy's `float_cmp`; that generated comparison is the macro's
// concern, not this test's, and an item-level allow can't reach the
// macro-emitted impls. Same convention as `form_for_derive.rs`.
#![allow(clippy::float_cmp)]

use autumn_web::current::with_actor;
use autumn_web::hooks::Patch;
use autumn_web::ledger::LedgerBreak;
use autumn_web::time::{SignedDuration, Timestamp, civil};
use autumn_web::version_history::VersionOp;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection as _};
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

diesel::table! {
    test_ledger_invoices (id) {
        id -> Int8,
        reference -> Text,
        amount_cents -> Int8,
        amount_rate -> Double,
        deleted_at -> Nullable<Timestamp>,
    }
}

diesel::table! {
    test_ledger_tenant_notes (id) {
        id -> Int8,
        body -> Text,
        tenant_id -> Text,
        deleted_at -> Nullable<Timestamp>,
    }
}

/// A tenant-scoped ledgered model, for the trigger-moved-tenant cases (#2319).
#[autumn_web::model(table = "test_ledger_tenant_notes")]
pub struct LedgerTenantNote {
    #[id]
    pub id: i64,
    pub body: String,
    #[allow(deprecated)]
    pub tenant_id: String,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(
    LedgerTenantNote,
    table = "test_ledger_tenant_notes",
    tenant_scoped,
    soft_delete,
    ledgered = true
)]
pub trait LedgerTenantNoteRepository {}

#[autumn_web::model(table = "test_ledger_invoices")]
pub struct LedgerInvoice {
    #[id]
    pub id: i64,
    pub reference: String,
    pub amount_cents: i64,
    /// The column this tier exists to test. Postgres `jsonb` renders numbers
    /// through `numeric`, so a value serde writes as `1e16` would come back as
    /// `10000000000000000` and re-canonicalize to different bytes than the ones
    /// that were hashed — `ledger_verify` would report tampering on an untouched
    /// chain. The snapshot column is `TEXT` on both tiers precisely to avoid
    /// that, and this column keeps the decision under test on the tier where it
    /// would actually bite.
    pub amount_rate: f64,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(
    LedgerInvoice,
    table = "test_ledger_invoices",
    soft_delete,
    ledgered = true
)]
pub trait LedgerInvoiceRepository {}

/// The migration SQL Autumn actually ships, applied verbatim — so a syntax
/// error or a schema change in `version_history_migrations/` fails this suite
/// rather than sailing past it.
const LEDGER_UP: &str =
    include_str!("../../version_history_migrations/20260826000000_create_ledger_revisions/up.sql");

/// The #2323 high-water marks, from the same shipped migration set.
///
/// Applied after `LEDGER_UP` because its backfill reads the revisions table.
const LEDGER_HIGH_WATER_UP: &str =
    include_str!("../../version_history_migrations/20260901213107_create_ledger_high_water/up.sql");

/// A `ledgered` repository implies `versioned`, so both tables must exist.
const VERSION_HISTORY_UP: &str =
    include_str!("../../version_history_migrations/20260526000000_create_version_history/up.sql");

async fn setup_pool() -> (
    Pool<AsyncPgConnection>,
    testcontainers::ContainerAsync<Postgres>,
) {
    let container = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres container");

    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");

    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(5).build().expect("pool");

    let mut conn = pool.get().await.expect("conn");
    for ddl in [
        "CREATE TABLE IF NOT EXISTS test_ledger_invoices (
             id BIGSERIAL PRIMARY KEY,
             reference TEXT NOT NULL,
             amount_cents BIGINT NOT NULL,
             amount_rate DOUBLE PRECISION NOT NULL,
             deleted_at TIMESTAMP
         )",
        "CREATE TABLE IF NOT EXISTS test_ledger_tenant_notes (
             id BIGSERIAL PRIMARY KEY,
             body TEXT NOT NULL,
             tenant_id TEXT NOT NULL,
             deleted_at TIMESTAMP
         )",
        VERSION_HISTORY_UP,
        LEDGER_UP,
        LEDGER_HIGH_WATER_UP,
    ] {
        conn.batch_execute(ddl)
            .await
            .unwrap_or_else(|err| panic!("apply DDL: {err}\n{ddl}"));
    }

    (pool, container)
}

const fn build_repo(pool: Pool<AsyncPgConnection>) -> PgLedgerInvoiceRepository {
    PgLedgerInvoiceRepository {
        pool,
        __autumn_read_route: autumn_web::repository::ReadRoute::Primary,
        __autumn_statement_timeout_ms: None,
        __autumn_slow_threshold: std::time::Duration::from_millis(500),
        __autumn_route: None,
    }
}

/// Byte-for-byte model comparison.
///
/// The models carry an `f64` column, so `#[derive(PartialEq)]` on them would
/// trip `clippy::float_cmp` from inside the `#[model]` expansion (where an
/// `#[allow]` on the struct does not reach). Comparing serialized forms is both
/// lint-clean and the stronger assertion: "byte-for-byte identical to what a
/// plain query would have returned" is exactly what the issue asks for.
fn assert_same_record<T: serde::Serialize>(left: &T, right: &T, context: &str) {
    assert_eq!(
        serde_json::to_string(left).expect("serialize left"),
        serde_json::to_string(right).expect("serialize right"),
        "{context}"
    );
}

#[allow(
    clippy::disallowed_methods,
    reason = "test asserts against real recorded_at values"
)]
fn now() -> Timestamp {
    Timestamp::now()
}

async fn tick() {
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
// One linear scenario — three writes, then chain shape, oracle reconstruction,
// diff, verify and head all asserted against it. Splitting it would mean
// re-running the container and the writes per assertion.
#[allow(clippy::too_many_lines)]
async fn ledger_records_chains_and_reconstructs_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let mut oracle: Vec<(Timestamp, LedgerInvoice)> = Vec::new();

    let created = with_actor("alice", async {
        repo.save(&NewLedgerInvoice {
            reference: "PG-1".to_string(),
            amount_cents: 100,
            // Exponential-notation territory: this is the value that would come
            // back renormalized from a `jsonb` column.
            amount_rate: 1e16,
        })
        .await
        .expect("insert")
    })
    .await;
    let id = created.id;
    tick().await;
    oracle.push((now(), created));
    tick().await;

    let updated = with_actor("alice", async {
        repo.update(
            id,
            &UpdateLedgerInvoice {
                amount_cents: Patch::Set(200),
                ..Default::default()
            },
        )
        .await
        .expect("update")
    })
    .await;
    tick().await;
    oracle.push((now(), updated));
    tick().await;

    let renamed = with_actor("bob", async {
        repo.update(
            id,
            &UpdateLedgerInvoice {
                reference: Patch::Set("PG-1-REV".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("second update")
    })
    .await;
    tick().await;
    oracle.push((now(), renamed));

    // Chain shape.
    let revisions = repo.ledger_revisions(id).await.expect("revisions");
    assert_eq!(
        revisions.iter().map(|r| r.op).collect::<Vec<_>>(),
        vec![VersionOp::Insert, VersionOp::Update, VersionOp::Update],
    );
    assert_eq!(
        revisions.iter().map(|r| r.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(revisions[0].prev_hash, None);
    assert_eq!(
        revisions[1].prev_hash.as_deref(),
        Some(revisions[0].hash.as_str())
    );
    assert_eq!(
        revisions[2].prev_hash.as_deref(),
        Some(revisions[1].hash.as_str())
    );
    assert_eq!(revisions[2].actor, "bob");

    // As-of reconstruction matches the oracle byte for byte at every instant.
    for (instant, expected) in &oracle {
        let reconstructed = repo
            .ledger_as_of(id, *instant)
            .await
            .expect("as-of read")
            .expect("the record existed at this instant");
        assert_same_record(
            &reconstructed,
            expected,
            &format!("as-of state at {instant}"),
        );
    }
    assert!(
        repo.ledger_as_of(id, oracle[0].0 - SignedDuration::from_secs(60))
            .await
            .expect("as-of read")
            .is_none(),
    );

    // A field-level diff across the first update.
    let diff = repo
        .ledger_diff(id, oracle[0].0, oracle[1].0)
        .await
        .expect("diff");
    assert_eq!(diff.changes.len(), 1, "{:?}", diff.changes);
    assert_eq!(diff.changes[0].column, "amount_cents");

    // An intact chain verifies and exports its head.
    let report = repo.ledger_verify(id).await.expect("verify");
    assert!(report.is_intact(), "{report:?}");
    let head = repo.ledger_head(id).await.expect("head").expect("a head");
    assert_eq!(report.head_hash.as_deref(), Some(head.hash.as_str()));
    assert_eq!(head.seq, 3);

    // Out-of-band mutation is detected at the tampered link.
    //
    // `snapshot` is TEXT, not JSONB — the whole point of this tier's float
    // column — so the jsonb helpers need explicit casts either side. Editing the
    // text directly would work too; going through jsonb keeps the tamper
    // expressed as "change this one field" rather than a string substitution
    // coupled to the canonical formatting.
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "UPDATE _autumn_ledger_revisions \
             SET snapshot = jsonb_set(snapshot::jsonb, '{amount_cents}', '999999')::text \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $1 AND seq = 2",
        )
        .bind::<diesel::sql_types::BigInt, _>(id)
        .execute(&mut conn)
        .await
        .expect("tamper");
    }
    let broken = repo
        .ledger_verify(id)
        .await
        .expect("verify")
        .broken
        .expect("mutation detected");
    // `jsonb` re-renders the text, so the edit also leaves canonical form.
    assert_eq!(broken.kind, LedgerBreak::SnapshotNotCanonical);
    assert_eq!(broken.seq, 2);
}

/// The float column above is the whole point of this test: it is the shape that
/// a `jsonb` snapshot column would silently corrupt.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_float_snapshot_round_trips_without_renormalization() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool);

    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-FLOAT".to_string(),
            amount_cents: 1,
            amount_rate: 1e16,
        })
        .await
        .expect("insert");

    // The stored bytes must be the bytes that were hashed.
    let report = repo.ledger_verify(created.id).await.expect("verify");
    assert!(
        report.is_intact(),
        "a float snapshot must survive storage byte-for-byte: {report:?}"
    );

    let reconstructed = repo
        .ledger_as_of(created.id, now() + SignedDuration::from_secs(1))
        .await
        .expect("as-of")
        .expect("state");
    assert_same_record(&reconstructed, &created, "as-of must reproduce the insert");

    // And a window with no writes reports no phantom change.
    let quiet = repo
        .ledger_diff(created.id, now(), now() + SignedDuration::from_secs(1))
        .await
        .expect("diff");
    assert!(quiet.is_empty(), "{quiet:?}");
}

/// `restore` is the sanctioned inverse of a ledgered delete, so it records one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn restore_records_a_revision_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool);

    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-3".to_string(),
            amount_cents: 5,
            amount_rate: 1.5,
        })
        .await
        .expect("insert");
    repo.delete_by_id(created.id).await.expect("soft delete");
    repo.restore(created.id).await.expect("restore");

    let revisions = repo.ledger_revisions(created.id).await.expect("revisions");
    assert_eq!(
        revisions.iter().map(|r| r.op).collect::<Vec<_>>(),
        vec![VersionOp::Insert, VersionOp::Delete, VersionOp::Update],
    );

    let live = repo
        .find_by_id(created.id)
        .await
        .expect("live read")
        .expect("live row");
    let reconstructed = repo
        .ledger_as_of(created.id, now() + SignedDuration::from_secs(1))
        .await
        .expect("as-of")
        .expect("state");
    assert_same_record(&reconstructed, &live, "as-of(now) must equal the live row");
    assert!(
        repo.ledger_verify(created.id)
            .await
            .expect("verify")
            .is_intact()
    );
}

/// A truncated tail leaves an internally perfect chain; only the live row
/// exposes it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn verify_detects_a_truncated_tail_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-4".to_string(),
            amount_cents: 1,
            amount_rate: 1.0,
        })
        .await
        .expect("insert");
    repo.update(
        created.id,
        &UpdateLedgerInvoice {
            amount_cents: Patch::Set(2),
            ..Default::default()
        },
    )
    .await
    .expect("update");

    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "DELETE FROM _autumn_ledger_revisions \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $1 AND seq = 2",
        )
        .bind::<diesel::sql_types::BigInt, _>(created.id)
        .execute(&mut conn)
        .await
        .expect("lop off the newest revision");
    }

    let broken = repo
        .ledger_verify(created.id)
        .await
        .expect("verify")
        .broken
        .expect("a truncated tail must be detected");
    assert_eq!(
        broken.kind,
        LedgerBreak::MissingRevision,
        "the #2323 mark outlives the revision it names, so the break is the \
         absent sequence number rather than a live row that merely disagrees"
    );
    assert_eq!(broken.seq, 2);

    // Cover the mark up too — the adversary the threat model concedes — and the
    // live-row cross-check still holds the line.
    resync_high_water_mark(&pool, created.id).await;
    let broken = repo
        .ledger_verify(created.id)
        .await
        .expect("verify")
        .broken
        .expect("the live row must still expose the truncation");
    assert_eq!(broken.kind, LedgerBreak::LiveStateMismatch);
    assert_eq!(broken.seq, 1);
}

/// Rewrite a record's #2323 high-water mark to agree with whatever revisions
/// survive, or remove it when none do — the `SQLite` tier's helper, on this tier.
async fn resync_high_water_mark(pool: &Pool<AsyncPgConnection>, record_id: i64) {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(
        "DELETE FROM _autumn_ledger_high_water \
         WHERE table_name = 'test_ledger_invoices' AND record_id = $1",
    )
    .bind::<diesel::sql_types::BigInt, _>(record_id)
    .execute(&mut conn)
    .await
    .expect("clear the mark");
    diesel::sql_query(
        "INSERT INTO _autumn_ledger_high_water \
         (table_name, tenant_key, record_id, high_seq, head_hash, recorded_at) \
         SELECT table_name, COALESCE(tenant_id, ''), record_id, seq, hash, recorded_at \
         FROM _autumn_ledger_revisions \
         WHERE table_name = 'test_ledger_invoices' AND record_id = $1 \
         ORDER BY seq DESC LIMIT 1",
    )
    .bind::<diesel::sql_types::BigInt, _>(record_id)
    .execute(&mut conn)
    .await
    .expect("re-establish the mark over the surviving chain");
}

/// The Postgres fork of #2323's headline case: delete the newest revision, then
/// let an ordinary write land. The append must allocate past the gap rather than
/// re-use the deleted sequence number — which on this tier means the
/// `_autumn_ledger_high_water` primary key, the `ON CONFLICT … DO UPDATE …
/// WHERE` upsert and the `clock_timestamp()` chain-state read all behaving as
/// the `SQLite` tier's do.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_post_truncation_append_leaves_a_gap_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-HW".to_string(),
            amount_cents: 1,
            amount_rate: 1.0,
        })
        .await
        .expect("insert");
    for step in 2..=3 {
        repo.update(
            created.id,
            &UpdateLedgerInvoice {
                amount_cents: Patch::Set(step),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    }

    let mark = repo
        .ledger_high_water(created.id)
        .await
        .expect("mark")
        .expect("a written record has a mark");
    assert_eq!(mark.seq, 3, "the mark tracks every append");
    let head = repo
        .ledger_head(created.id)
        .await
        .expect("head")
        .expect("head");
    assert_eq!(mark.hash, head.hash, "the mark names the head revision");
    assert_eq!(mark.recorded_at, head.recorded_at);

    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "DELETE FROM _autumn_ledger_revisions \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $1 AND seq = 3",
        )
        .bind::<diesel::sql_types::BigInt, _>(created.id)
        .execute(&mut conn)
        .await
        .expect("lop off the newest revision");
    }

    repo.update(
        created.id,
        &UpdateLedgerInvoice {
            amount_cents: Patch::Set(4_242),
            ..Default::default()
        },
    )
    .await
    .expect("an ordinary write lands after the truncation");

    let revisions = repo.ledger_revisions(created.id).await.expect("revisions");
    assert_eq!(
        revisions.iter().map(|r| r.seq).collect::<Vec<_>>(),
        vec![1, 2, 4],
        "the append must allocate past the deleted sequence number"
    );

    let broken = repo
        .ledger_verify(created.id)
        .await
        .expect("verify")
        .broken
        .expect("the gap the append left must be reported");
    assert_eq!(broken.kind, LedgerBreak::MissingRevision);
    assert_eq!(broken.seq, 3);
}

/// The Postgres fork of the transaction-time guarantee: `recorded_at` comes from
/// `clock_timestamp()` and is clamped against the chain's floor, so it is
/// non-decreasing along a chain however the writing host's clock behaves.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn transaction_time_comes_from_the_database_and_never_regresses_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let before = now();
    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-TT".to_string(),
            amount_cents: 1,
            amount_rate: 1.0,
        })
        .await
        .expect("insert");
    for step in 2..=4 {
        repo.update(
            created.id,
            &UpdateLedgerInvoice {
                amount_cents: Patch::Set(step),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    }

    let recorded: Vec<Timestamp> = repo
        .ledger_revisions(created.id)
        .await
        .expect("revisions")
        .iter()
        .map(|r| r.recorded_at)
        .collect();
    assert_eq!(recorded.len(), 4);
    assert!(
        recorded.windows(2).all(|w| w[0] <= w[1]),
        "transaction time must be non-decreasing along a chain: {recorded:?}"
    );
    // The container's clock and this host's are the same machine here, so this
    // is a sanity bound rather than a skew test: what it pins is that
    // `clock_timestamp()` advances per statement rather than being frozen at the
    // transaction's start, which `now()` would have been.
    assert!(
        recorded[0] >= before - SignedDuration::from_mins(5),
        "the database clock read is a real instant: {:?}",
        recorded[0]
    );
    assert!(
        recorded[0] < recorded[3],
        "four separate writes must not share one frozen transaction timestamp"
    );

    // The mark's instant is the floor only where it is the *only* floor: after
    // the revision that carried the real instant is gone. Lop the head off and
    // push the mark forward, as a fast host clock would have left it.
    let ahead = autumn_web::ledger::truncate_to_micros(now() + SignedDuration::from_mins(30));
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "DELETE FROM _autumn_ledger_revisions \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $1 AND seq = 4",
        )
        .bind::<diesel::sql_types::BigInt, _>(created.id)
        .execute(&mut conn)
        .await
        .expect("lop off the newest revision");
        diesel::sql_query(
            "UPDATE _autumn_ledger_high_water SET recorded_at = $1 \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $2",
        )
        .bind::<diesel::sql_types::Timestamptz, _>(autumn_web::db::SqlTimestamp(ahead))
        .bind::<diesel::sql_types::BigInt, _>(created.id)
        .execute(&mut conn)
        .await
        .expect("move the record's transaction-time floor forward");
    }

    repo.update(
        created.id,
        &UpdateLedgerInvoice {
            amount_cents: Patch::Set(7),
            ..Default::default()
        },
    )
    .await
    .expect("update");

    let revisions = repo.ledger_revisions(created.id).await.expect("revisions");
    let head = revisions.last().expect("head");
    assert!(
        head.recorded_at >= ahead,
        "a write behind the chain's floor must be clamped up to it: {} < {ahead}",
        head.recorded_at
    );
    assert!(
        revisions
            .windows(2)
            .all(|w| w[0].recorded_at <= w[1].recorded_at),
        "still non-decreasing across the gap the deleted revision left"
    );
    // The clamped instant is the one that was hashed *and* the one Postgres
    // stored — a `TIMESTAMPTZ` round-trip that lost precision would surface here
    // as a `HashMismatch` on an untampered revision.
    assert_eq!(
        head.compute_hash(),
        head.hash,
        "the stored transaction time must be the value that was hashed"
    );
}

/// The floor is a clamp, not a ratchet: past the tolerated skew the Postgres arm
/// refuses the write rather than hashing a far-future instant into the chain.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_poisoned_transaction_time_floor_refuses_the_write_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-RATCHET".to_string(),
            amount_cents: 1,
            amount_rate: 1.0,
        })
        .await
        .expect("insert");
    repo.update(
        created.id,
        &UpdateLedgerInvoice {
            amount_cents: Patch::Set(2),
            ..Default::default()
        },
    )
    .await
    .expect("update");

    let far =
        autumn_web::ledger::truncate_to_micros(now() + SignedDuration::from_hours(365 * 900 * 24));
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "DELETE FROM _autumn_ledger_revisions \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $1 AND seq = 2",
        )
        .bind::<diesel::sql_types::BigInt, _>(created.id)
        .execute(&mut conn)
        .await
        .expect("lop off the newest revision");
        diesel::sql_query(
            "UPDATE _autumn_ledger_high_water SET recorded_at = $1 \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $2",
        )
        .bind::<diesel::sql_types::Timestamptz, _>(autumn_web::db::SqlTimestamp(far))
        .bind::<diesel::sql_types::BigInt, _>(created.id)
        .execute(&mut conn)
        .await
        .expect("poison the record's transaction-time floor");
    }

    assert!(
        repo.update(
            created.id,
            &UpdateLedgerInvoice {
                amount_cents: Patch::Set(3),
                ..Default::default()
            },
        )
        .await
        .is_err(),
        "a poisoned floor must refuse the write on this tier too"
    );
    assert!(
        repo.ledger_revisions(created.id)
            .await
            .expect("revisions")
            .iter()
            .all(|r| r.recorded_at < far),
        "nothing was written, so nothing was poisoned"
    );
}

/// The Postgres fork of the write-path cross-checks: deleting the revision *and*
/// the mark must not let ordinary traffic re-create both and launder the
/// truncation away.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_append_refuses_to_re_create_a_deleted_mark_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-RECREATE".to_string(),
            amount_cents: 1,
            amount_rate: 1.0,
        })
        .await
        .expect("insert");
    repo.update(
        created.id,
        &UpdateLedgerInvoice {
            amount_cents: Patch::Set(2),
            ..Default::default()
        },
    )
    .await
    .expect("update");

    {
        let mut conn = pool.get().await.expect("conn");
        for sql in [
            "DELETE FROM _autumn_ledger_revisions \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $1 AND seq = 2",
            "DELETE FROM _autumn_ledger_high_water \
             WHERE table_name = 'test_ledger_invoices' AND record_id = $1",
        ] {
            diesel::sql_query(sql)
                .bind::<diesel::sql_types::BigInt, _>(created.id)
                .execute(&mut conn)
                .await
                .expect("cover both tables");
        }
    }

    assert!(
        repo.update(
            created.id,
            &UpdateLedgerInvoice {
                amount_cents: Patch::Set(3),
                ..Default::default()
            },
        )
        .await
        .is_err(),
        "an append over a chain whose mark is gone must refuse"
    );
    let broken = repo
        .ledger_verify(created.id)
        .await
        .expect("verify")
        .broken
        .expect("the missing mark is still reported");
    assert_eq!(broken.kind, LedgerBreak::HighWaterMissing);
}

/// The Postgres `DISTINCT ON` backfill, over chains that already exist. Every
/// other test's `setup_pool` applies the migration to an empty ledger, so this
/// is the only place the backfill statement runs over data — and the only place
/// the `LOCK TABLE` is exercised at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_migration_backfills_existing_chains_on_postgres() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let mut ids = Vec::new();
    for n in 0..2 {
        let created = repo
            .save(&NewLedgerInvoice {
                reference: format!("PG-PRE-{n}"),
                amount_cents: 1,
                amount_rate: 1.0,
            })
            .await
            .expect("insert");
        for step in 0..=n {
            repo.update(
                created.id,
                &UpdateLedgerInvoice {
                    amount_cents: Patch::Set(i64::from(step) + 2),
                    ..Default::default()
                },
            )
            .await
            .expect("update");
        }
        ids.push(created.id);
    }

    // Drop every mark, leaving exactly what a pre-#2323 ledger looks like, then
    // re-apply the shipped migration: its DDL is `IF NOT EXISTS` and its
    // backfill is `ON CONFLICT DO NOTHING`, so what runs is the backfill.
    {
        let mut conn = pool.get().await.expect("conn");
        conn.batch_execute("DELETE FROM _autumn_ledger_high_water")
            .await
            .expect("un-mark every chain");
        conn.batch_execute(LEDGER_HIGH_WATER_UP)
            .await
            .expect("apply the high-water migration over an existing ledger");
    }

    for id in &ids {
        let mark = repo
            .ledger_high_water(*id)
            .await
            .expect("mark")
            .expect("the backfill must have marked this chain");
        let head = repo.ledger_head(*id).await.expect("head").expect("head");
        assert_eq!(mark.seq, head.seq);
        assert_eq!(mark.hash, head.hash);
        assert_eq!(mark.recorded_at, head.recorded_at);
        assert!(repo.ledger_verify(*id).await.expect("verify").is_intact());
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn soft_delete_appends_a_revision_and_the_chain_index_refuses_a_fork() {
    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool.clone());

    let created = repo
        .save(&NewLedgerInvoice {
            reference: "PG-2".to_string(),
            amount_cents: 10,
            amount_rate: 2.5,
        })
        .await
        .expect("insert");
    let id = created.id;
    repo.delete_by_id(id).await.expect("soft delete");

    let revisions = repo.ledger_revisions(id).await.expect("revisions");
    assert_eq!(
        revisions.iter().map(|r| r.op).collect::<Vec<_>>(),
        vec![VersionOp::Insert, VersionOp::Delete],
        "a ledgered soft-delete records a revision rather than erasing history"
    );
    assert!(repo.ledger_verify(id).await.expect("verify").is_intact());

    // A soft-deleted record still reconstructs, carrying the deleted_at a
    // `with_deleted()` query would have shown.
    let latest = repo
        .ledger_as_of(id, now() + SignedDuration::from_secs(1))
        .await
        .expect("as-of")
        .expect("state exists");
    assert!(latest.deleted_at.is_some());

    // The expression unique index refuses a duplicated sequence number, so a
    // race that slipped past the write transaction's row lock is a hard error.
    let mut conn = pool.get().await.expect("conn");
    let forked = diesel::sql_query(
        "INSERT INTO _autumn_ledger_revisions \
         (table_name, tenant_id, record_id, seq, op, actor, snapshot, valid_from, \
          recorded_at, prev_hash, hash) \
         SELECT table_name, tenant_id, record_id, seq, op, actor, snapshot, valid_from, \
                recorded_at, prev_hash, 'duplicate' \
         FROM _autumn_ledger_revisions \
         WHERE table_name = 'test_ledger_invoices' AND record_id = $1 AND seq = 1",
    )
    .bind::<diesel::sql_types::BigInt, _>(id)
    .execute(&mut conn)
    .await;
    assert!(forked.is_err(), "the chain unique index must refuse a fork");
}

// ── #2319: has_many(through) into a ledgered join table ─────────────

diesel::table! {
    test_ledger_link_posts (id) {
        id -> Int8,
        title -> Text,
    }
}

diesel::table! {
    test_ledger_link_tags (id) {
        id -> Int8,
        name -> Text,
    }
}

#[autumn_web::model(table = "test_ledger_link_tags")]
pub struct TestLedgerLinkTag {
    #[id]
    pub id: i64,
    pub name: String,
}

#[autumn_web::repository(TestLedgerLinkTag, table = "test_ledger_link_tags")]
pub trait TestLedgerLinkTagRepository {}

#[autumn_web::model(table = "test_ledger_link_posts")]
#[has_many(
    TestLedgerLinkTag,
    through = test_ledger_post_tags,
    name = tags,
    fk = post_id,
    target_fk = tag_id,
    helper = tag
)]
pub struct LedgerLinkPost {
    #[id]
    pub id: i64,
    pub title: String,
}

#[autumn_web::repository(LedgerLinkPost, table = "test_ledger_link_posts")]
pub trait LedgerLinkPostRepository {}

/// The ledgered join table. Its own module: the `has_many(through)` macro
/// declares a hidden table of the same name in the parent scope.
mod link_rows {
    use autumn_web::time::civil;

    diesel::table! {
        test_ledger_post_tags (id) {
            id -> Int8,
            post_id -> Int8,
            tag_id -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }

    #[autumn_web::model(table = "test_ledger_post_tags")]
    pub struct LedgerPostTag {
        #[id]
        pub id: i64,
        pub post_id: i64,
        pub tag_id: i64,
        #[default]
        pub deleted_at: Option<civil::DateTime>,
    }

    #[autumn_web::repository(
        LedgerPostTag,
        table = "test_ledger_post_tags",
        soft_delete,
        ledgered = true
    )]
    pub trait LedgerPostTagRepository {}
}

/// `add_*` / `remove_*` / `set_*` write the join table with raw SQL, which
/// records no revision. On a ledgered join table they are refused.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_link_write_into_a_ledgered_join_table_is_refused() {
    let (pool, _container) = setup_pool().await;
    {
        let mut conn = pool.get().await.expect("conn");
        conn.batch_execute(
            "CREATE TABLE test_ledger_link_posts (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL);
             CREATE TABLE test_ledger_link_tags (id BIGSERIAL PRIMARY KEY, name TEXT NOT NULL);
             CREATE TABLE test_ledger_post_tags (
                 id BIGSERIAL PRIMARY KEY,
                 post_id BIGINT NOT NULL,
                 tag_id BIGINT NOT NULL,
                 deleted_at TIMESTAMP,
                 UNIQUE (post_id, tag_id)
             );",
        )
        .await
        .expect("link tables");
    }
    let posts = PgLedgerLinkPostRepository::with_pool_untracked(pool.clone());
    let tags = PgTestLedgerLinkTagRepository::with_pool_untracked(pool.clone());
    let links = link_rows::PgLedgerPostTagRepository::with_pool_untracked(pool);
    let post = posts
        .save(&NewLedgerLinkPost {
            title: "p".to_string(),
        })
        .await
        .expect("post");
    let tag = tags
        .save(&NewTestLedgerLinkTag {
            name: "t".to_string(),
        })
        .await
        .expect("tag");

    let refused = |err: &autumn_web::AutumnError| match err
        .downcast_chain_ref::<autumn_web::ledger::LedgerError>()
    {
        Some(autumn_web::ledger::LedgerError::OutOfBandWrite { table, path }) => {
            assert_eq!(table, "test_ledger_post_tags");
            assert_eq!(*path, "has_many through");
        }
        other => panic!("expected OutOfBandWrite, got {other:?}"),
    };
    refused(&posts.add_tag(post.id, tag.id).await.expect_err("add"));
    refused(&posts.remove_tag(post.id, tag.id).await.expect_err("remove"));
    refused(&posts.set_tags(post.id, &[tag.id]).await.expect_err("set"));
    {
        use link_rows::LedgerPostTagRepository as _;
        assert!(links.find_all().await.expect("list").is_empty());
    }
}

/// A keyset walk over several pages on Postgres (#2319). It joins up to the
/// full read, and `ledger_verify` pages through the same chain.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn ledger_revisions_page_walks_the_chain_on_postgres() {
    use autumn_web::ledger::LedgerPageRequest;

    let (pool, _container) = setup_pool().await;
    let repo = build_repo(pool);
    let created = repo
        .save(&NewLedgerInvoice {
            reference: "INV-P".to_string(),
            amount_cents: 0,
            amount_rate: 1e16,
        })
        .await
        .expect("insert");
    for amount in 1..=4 {
        repo.update(
            created.id,
            &UpdateLedgerInvoice {
                amount_cents: Patch::Set(amount),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    }

    let mut seqs = Vec::new();
    let mut request = LedgerPageRequest::first(2);
    let mut pages = 0;
    loop {
        let page = repo
            .ledger_revisions_page(created.id, request)
            .await
            .expect("page");
        pages += 1;
        seqs.extend(page.revisions.iter().map(|r| r.seq));
        match page.next_request(2) {
            Some(next) => request = next,
            None => break,
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
    let full: Vec<i64> = repo
        .ledger_revisions(created.id)
        .await
        .expect("full read")
        .iter()
        .map(|r| r.seq)
        .collect();
    assert_eq!(seqs, full);
    let report = repo.ledger_verify(created.id).await.expect("verify");
    assert!(report.is_intact(), "{report:?}");
    assert_eq!(report.revisions_checked, 5);
}

/// A BEFORE trigger that rewrites `tenant_id` during a restore puts the new
/// tenant into the `RETURNING` row and the reload alike, so only a comparison
/// with the pre-restore row sees it. The restore is refused and rolled back
/// (#2319). `SQLite` cannot run this case: its BEFORE triggers cannot set `NEW`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_before_trigger_cannot_move_a_ledgered_row_during_restore() {
    let (pool, _container) = setup_pool().await;
    let repo = PgLedgerTenantNoteRepository::with_pool_untracked(pool.clone());

    autumn_web::tenancy::with_tenant("tenant-a".to_string(), async {
        let id = repo
            .save(&NewLedgerTenantNote {
                body: "note".to_string(),
                tenant_id: "tenant-a".to_string(),
            })
            .await
            .expect("insert")
            .id;
        repo.delete_by_id(id).await.expect("delete");
        {
            let mut conn = pool.get().await.expect("conn");
            conn.batch_execute(
                "CREATE FUNCTION test_ledger_move_tenant() RETURNS trigger AS $$ \
                 BEGIN NEW.tenant_id := 'tenant-b'; RETURN NEW; END $$ LANGUAGE plpgsql; \
                 CREATE TRIGGER test_ledger_move_on_restore \
                 BEFORE UPDATE OF deleted_at ON test_ledger_tenant_notes FOR EACH ROW \
                 WHEN (NEW.deleted_at IS NULL) EXECUTE FUNCTION test_ledger_move_tenant()",
            )
            .await
            .expect("install trigger");
        }

        let err = repo
            .restore(id)
            .await
            .expect_err("the restore moves the row");
        match err.downcast_chain_ref::<autumn_web::ledger::LedgerError>() {
            Some(autumn_web::ledger::LedgerError::TenantChange { table, record_id }) => {
                assert_eq!(table, "test_ledger_tenant_notes");
                assert_eq!(*record_id, id);
            }
            other => panic!("expected TenantChange, got {other:?}"),
        }
        assert!(
            repo.find_by_id(id).await.expect("read").is_none(),
            "the restore rolled back"
        );
        let report = repo.ledger_verify(id).await.expect("verify");
        assert!(report.is_intact(), "{report:?}");
        assert_eq!(report.revisions_checked, 2);
    })
    .await;
}

/// Records the SQL of each statement on one connection (#3345).
#[derive(Clone, Default)]
struct StatementLog(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl diesel::connection::Instrumentation for StatementLog {
    fn on_connection_event(&mut self, event: diesel::connection::InstrumentationEvent<'_>) {
        if let diesel::connection::InstrumentationEvent::StartQuery { query, .. } = event {
            self.0
                .lock()
                .expect("statement log lock")
                .push(query.to_string());
        }
    }
}

impl StatementLog {
    /// Run `write`, then count its history, ledger and reload statements.
    async fn bookkeeping<F: std::future::Future<Output = ()>>(&self, write: F) -> usize {
        self.0.lock().expect("statement log lock").clear();
        write.await;
        self.0
            .lock()
            .expect("statement log lock")
            .iter()
            .filter(|sql| {
                sql.contains("_autumn_version_history")
                    || sql.contains("_autumn_ledger_")
                    || (sql.trim_start().starts_with("SELECT")
                        && sql.contains("FROM \"test_ledger_invoices\""))
            })
            .count()
    }
}

/// The history, ledger and reload statements of a bulk write do not grow with
/// the batch size on Postgres. Before #3345 each row cost 5 statements.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn bulk_ledger_statements_do_not_grow_with_the_batch_on_postgres() {
    use diesel_async::AsyncConnection as _;

    let (_shared, container) = setup_pool().await;
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    // One connection, so the log sees every statement of the repository.
    let pool = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url))
        .max_size(1)
        .build()
        .expect("pool");
    let log = StatementLog::default();
    pool.get()
        .await
        .expect("conn")
        .set_instrumentation(log.clone());
    let repo = build_repo(pool);

    let invoices = |prefix: &str, n: i64| -> Vec<NewLedgerInvoice> {
        (0..n)
            .map(|i| NewLedgerInvoice {
                reference: format!("{prefix}-{i}"),
                amount_cents: i,
                amount_rate: 1e16,
            })
            .collect()
    };

    let mut small = Vec::new();
    let save_small = log
        .bookkeeping(async {
            small = repo.save_many(&invoices("S", 3)).await.expect("save_many");
        })
        .await;
    let mut large = Vec::new();
    let save_large = log
        .bookkeeping(async {
            large = repo
                .save_many(&invoices("L", 400))
                .await
                .expect("save_many");
        })
        .await;
    assert_eq!(save_small, save_large, "save_many");
    // History INSERT, reload, chain-state read, revision INSERT, mark upsert.
    assert_eq!(save_small, 5, "save_many");

    let small_ids: Vec<i64> = small.iter().map(|r| r.id).collect();
    let large_ids: Vec<i64> = large.iter().map(|r| r.id).collect();
    let changes = UpdateLedgerInvoice {
        amount_cents: Patch::Set(9),
        ..Default::default()
    };
    let update_small = log
        .bookkeeping(async {
            repo.update_many(&small_ids, &changes)
                .await
                .expect("update_many");
        })
        .await;
    let update_large = log
        .bookkeeping(async {
            repo.update_many(&large_ids, &changes)
                .await
                .expect("update_many");
        })
        .await;
    assert_eq!(update_small, update_large, "update_many");
    assert!(update_small >= 5, "update_many: {update_small}");

    let delete_small = log
        .bookkeeping(async {
            repo.delete_many(&small_ids).await.expect("delete_many");
        })
        .await;
    let delete_large = log
        .bookkeeping(async {
            repo.delete_many(&large_ids).await.expect("delete_many");
        })
        .await;
    assert_eq!(delete_small, delete_large, "delete_many");
    assert!(delete_small >= 5, "delete_many: {delete_small}");

    for id in small_ids.iter().chain(&large_ids) {
        let chain = repo.ledger_revisions(*id).await.expect("revisions");
        assert_eq!(
            chain.iter().map(|r| r.op).collect::<Vec<_>>(),
            vec![VersionOp::Insert, VersionOp::Update, VersionOp::Delete],
            "record {id}"
        );
        let report = repo.ledger_verify(*id).await.expect("verify");
        assert!(report.is_intact(), "record {id}: {report:?}");
    }
}

#[derive(diesel::QueryableByName)]
struct PreparedText {
    #[diesel(sql_type = diesel::sql_types::Text)]
    statement: String,
}

/// Each ledgered write reads the chain head, appends a revision, moves the
/// high-water mark and appends a version-history row. Those statements run
/// on every write, so the connection keeps them prepared instead of
/// preparing and closing them each time.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn ledgered_write_statements_stay_prepared_on_postgres() {
    let (pool, _container) = setup_pool().await;
    // One connection: every write below runs on the one we inspect.
    pool.resize(1);
    let repo = build_repo(pool.clone());

    for n in 0..3 {
        let created = repo
            .save(&NewLedgerInvoice {
                reference: format!("PG-PREP-{n}"),
                amount_cents: n,
                amount_rate: 0.5,
            })
            .await
            .expect("insert");
        repo.update(
            created.id,
            &UpdateLedgerInvoice {
                amount_cents: Patch::Set(n + 100),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    }

    let mut conn = pool.get().await.expect("conn");
    let prepared: Vec<String> = diesel::sql_query("SELECT statement FROM pg_prepared_statements")
        .load::<PreparedText>(&mut *conn)
        .await
        .expect("read prepared statements")
        .into_iter()
        .map(|row| row.statement)
        .collect();
    for start in [
        "SELECT clock_timestamp() AS db_now, ",
        "INSERT INTO _autumn_ledger_revisions ",
        "INSERT INTO _autumn_ledger_high_water ",
        "INSERT INTO _autumn_version_history ",
    ] {
        let count = prepared
            .iter()
            .filter(|statement| statement.starts_with(start))
            .count();
        assert_eq!(
            count, 1,
            "{start:?} is prepared once and kept: {prepared:#?}"
        );
    }
}
