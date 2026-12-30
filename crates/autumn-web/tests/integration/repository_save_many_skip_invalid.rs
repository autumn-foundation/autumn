//! `save_many_skip_invalid` with rows that Postgres rejects.
//!
//! One rejected row must not send the other rows of its chunk one by one, and
//! each rejected row is still reported with its own index and its own error.
//!
//! **Requires Docker** (testcontainers).

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::sync::Mutex;

use autumn_web::AutumnResult;
use autumn_web::hooks::{MutationContext, MutationHooks};
use autumn_web::test::TestDb;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};

const COMMIT_HOOK_UP: &str = include_str!(
    "../../repository_commit_hook_migrations/20260515000000_create_repository_commit_hook_queue/up.sql"
);

const ROWS: usize = 1_300;

/// The code of every row that `after_create` saw, in order.
static CREATED: Mutex<Vec<String>> = Mutex::new(Vec::new());

diesel::table! {
    ssi_plain (id) {
        id -> Int8,
        code -> Text,
        amount -> Int8,
    }
}
diesel::table! {
    ssi_hooked (id) {
        id -> Int8,
        code -> Text,
        amount -> Int8,
    }
}
diesel::table! {
    ssi_queued (id) {
        id -> Int8,
        code -> Text,
        amount -> Int8,
    }
}

#[autumn_web::model(table = "ssi_plain")]
pub struct SsiPlain {
    #[id]
    pub id: i64,
    pub code: String,
    pub amount: i64,
}

#[autumn_web::repository(SsiPlain, table = "ssi_plain")]
pub trait SsiPlainRepository {}

#[autumn_web::model(table = "ssi_hooked")]
pub struct SsiHooked {
    #[id]
    pub id: i64,
    pub code: String,
    pub amount: i64,
}

#[derive(Clone, Default)]
pub struct SsiHookedHooks;

impl MutationHooks for SsiHookedHooks {
    type Model = SsiHooked;
    type NewModel = NewSsiHooked;
    type UpdateModel = UpdateSsiHooked;

    async fn after_create(
        &self,
        _ctx: &mut MutationContext,
        record: &SsiHooked,
    ) -> AutumnResult<()> {
        CREATED.lock().expect("log").push(record.code.clone());
        Ok(())
    }
}

#[autumn_web::repository(SsiHooked, table = "ssi_hooked", hooks = SsiHookedHooks)]
pub trait SsiHookedRepository {}

#[autumn_web::model(table = "ssi_queued")]
pub struct SsiQueued {
    #[id]
    pub id: i64,
    pub code: String,
    pub amount: i64,
}

#[derive(Clone, Default)]
pub struct SsiQueuedHooks;

impl MutationHooks for SsiQueuedHooks {
    type Model = SsiQueued;
    type NewModel = NewSsiQueued;
    type UpdateModel = UpdateSsiQueued;
}

#[autumn_web::repository(
    SsiQueued,
    table = "ssi_queued",
    hooks = SsiQueuedHooks,
    commit_hooks = true
)]
pub trait SsiQueuedRepository {}

#[derive(diesel::QueryableByName)]
struct CountRow {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

async fn count(pool: &Pool<AsyncPgConnection>, expression: &str, from: &str) -> i64 {
    let mut conn = pool.get().await.expect("checkout");
    diesel::sql_query(format!("SELECT {expression} AS n FROM {from}"))
        .get_result::<CountRow>(&mut conn)
        .await
        .expect("count")
        .n
}

/// The number of transactions that wrote the rows of `table`.
async fn transactions(pool: &Pool<AsyncPgConnection>, table: &str) -> i64 {
    count(pool, "COUNT(DISTINCT xmin::text)", table).await
}

async fn setup(table: &str) -> TestDb {
    let db = TestDb::new().await;
    let mut conn = db.pool().get().await.expect("checkout");
    conn.batch_execute(COMMIT_HOOK_UP)
        .await
        .expect("hook queue");
    conn.batch_execute(&format!(
        "CREATE TABLE {table} ( \
             id BIGSERIAL PRIMARY KEY, \
             code TEXT NOT NULL UNIQUE, \
             amount BIGINT NOT NULL CHECK (amount >= 0 AND 1 / (amount - 7777) < 2))"
    ))
    .await
    .expect("table");
    drop(conn);
    db
}

/// A rejected row and a part of its error.
type Rejected = (usize, &'static str);

/// The input as `(code, amount)`, and the text that each rejected row's error
/// must hold.
fn input() -> (Vec<(String, i64)>, Vec<Rejected>) {
    let mut rows: Vec<(String, i64)> = (0_i64..)
        .take(ROWS)
        .map(|n| (format!("code-{n}"), n))
        .collect();
    // A repeated code: the first of the two rows stays.
    let taken_by_row_17 = rows[17].0.clone();
    rows[640].0 = taken_by_row_17;
    rows[641].1 = -1;
    // Not a constraint, so the error must still come from its own row.
    rows[645].1 = 7_777;
    // The last row, in the second chunk.
    rows[ROWS - 1].1 = -5;
    let rejected = vec![
        (640, "_code_key"),
        (641, "_amount_check"),
        (645, "division by zero"),
        (ROWS - 1, "_amount_check"),
    ];
    (rows, rejected)
}

/// Check one call against [`input`].
fn check(
    rows: &[(String, i64)],
    rejected: &[(usize, &str)],
    saved: &[(i64, String)],
    failures: &[(usize, autumn_web::AutumnError)],
) {
    let good: Vec<&String> = rows
        .iter()
        .enumerate()
        .filter(|(index, _)| !rejected.iter().any(|(bad, _)| bad == index))
        .map(|(_, (code, _))| code)
        .collect();
    let codes: Vec<&String> = saved.iter().map(|(_, code)| code).collect();
    assert_eq!(codes, good, "saved rows, in input order");
    assert!(saved.is_sorted_by_key(|(id, _)| *id));
    assert_eq!(
        failures.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        rejected.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
    );
    for ((index, error), (_, text)) in failures.iter().zip(rejected) {
        assert!(error.to_string().contains(text), "row {index}: {error}");
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn rejected_rows_do_not_send_their_chunk_one_by_one() {
    let db = setup("ssi_plain").await;
    let repo = PgSsiPlainRepository::with_pool_untracked(db.pool());
    let (rows, rejected) = input();
    let new: Vec<NewSsiPlain> = rows
        .iter()
        .map(|(code, amount)| NewSsiPlain {
            code: code.clone(),
            amount: *amount,
        })
        .collect();

    let (saved, failures) = repo.save_many_skip_invalid(&new).await.expect("import");
    let saved: Vec<(i64, String)> = saved.into_iter().map(|row| (row.id, row.code)).collect();
    check(&rows, &rejected, &saved, &failures);
    let stored = count(&db.pool(), "COUNT(*)", "ssi_plain").await;
    assert_eq!(usize::try_from(stored).expect("fits"), saved.len());
    let transactions = transactions(&db.pool(), "ssi_plain").await;
    assert!(transactions < 130, "{transactions} transactions");
}

/// A booking table forbids overlaps with an exclusion constraint. A row that
/// overlaps an earlier one is reported alone, like a duplicate key.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_row_that_breaks_an_exclusion_constraint_is_skipped_alone() {
    let db = setup("ssi_plain").await;
    let mut conn = db.pool().get().await.expect("checkout");
    conn.batch_execute(
        "ALTER TABLE ssi_plain ADD CONSTRAINT ssi_plain_no_overlap \
         EXCLUDE USING gist (int8range(amount, amount + 10) WITH &&)",
    )
    .await
    .expect("constraint");
    drop(conn);
    let repo = PgSsiPlainRepository::with_pool_untracked(db.pool());
    let new = [("a", 0), ("b", 5), ("c", 20)].map(|(code, amount)| NewSsiPlain {
        code: code.to_owned(),
        amount,
    });

    let (saved, failures) = repo.save_many_skip_invalid(&new).await.expect("import");
    let codes: Vec<&str> = saved.iter().map(|row| row.code.as_str()).collect();
    assert_eq!(codes, ["a", "c"]);
    let [(1, error)] = failures.as_slice() else {
        panic!("one failure, for row 1: {failures:?}");
    };
    assert!(error.to_string().contains("ssi_plain_no_overlap"));
}

/// A value that Postgres cannot store is reported for its own row, also when
/// no constraint is broken and the row is alone in a later chunk.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_value_that_postgres_cannot_store_is_skipped_alone() {
    let db = setup("ssi_plain").await;
    let mut conn = db.pool().get().await.expect("checkout");
    conn.batch_execute("ALTER TABLE ssi_plain ALTER code TYPE varchar(20)")
        .await
        .expect("column");
    drop(conn);
    let repo = PgSsiPlainRepository::with_pool_untracked(db.pool());
    let mut new: Vec<NewSsiPlain> = (0_i64..)
        .take(1_001)
        .map(|n| NewSsiPlain {
            code: format!("code-{n}"),
            amount: n,
        })
        .collect();
    new[3].code = "a code of more than twenty letters".to_owned();
    new[1_000].code = "nul\0".to_owned();

    let (saved, failures) = repo.save_many_skip_invalid(&new).await.expect("import");
    assert_eq!(saved.len(), 999);
    let [(3, too_long), (1_000, nul)] = failures.as_slice() else {
        panic!("one failure for each bad row: {failures:?}");
    };
    assert!(
        too_long.to_string().contains("value too long"),
        "{too_long}"
    );
    assert!(nul.to_string().contains("NUL"), "{nul}");
}

/// An error that no row caused still ends the call.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_missing_table_ends_the_call() {
    let db = setup("ssi_plain").await;
    let mut conn = db.pool().get().await.expect("checkout");
    conn.batch_execute("DROP TABLE ssi_plain")
        .await
        .expect("drop");
    drop(conn);
    let repo = PgSsiPlainRepository::with_pool_untracked(db.pool());
    let new = [NewSsiPlain {
        code: "a".to_owned(),
        amount: 0,
    }];
    let error = repo
        .save_many_skip_invalid(&new)
        .await
        .expect_err("no table");
    assert!(error.to_string().contains("does not exist"), "{error}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn after_create_sees_each_saved_row_once_and_in_order() {
    let db = setup("ssi_hooked").await;
    let repo = PgSsiHookedRepository::with_pool_untracked(db.pool());
    let (rows, rejected) = input();
    let new: Vec<NewSsiHooked> = rows
        .iter()
        .map(|(code, amount)| NewSsiHooked {
            code: code.clone(),
            amount: *amount,
        })
        .collect();

    let (saved, failures) = repo.save_many_skip_invalid(&new).await.expect("import");
    let saved: Vec<(i64, String)> = saved.into_iter().map(|row| (row.id, row.code)).collect();
    check(&rows, &rejected, &saved, &failures);
    let created = std::mem::take(&mut *CREATED.lock().expect("log"));
    let codes: Vec<String> = saved.into_iter().map(|(_, code)| code).collect();
    assert_eq!(created, codes);
    let transactions = transactions(&db.pool(), "ssi_hooked").await;
    assert!(transactions < 130, "{transactions} transactions");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn each_saved_row_queues_one_commit_hook() {
    let db = setup("ssi_queued").await;
    let repo = PgSsiQueuedRepository::with_pool_untracked(db.pool());
    let (rows, rejected) = input();
    let new: Vec<NewSsiQueued> = rows
        .iter()
        .map(|(code, amount)| NewSsiQueued {
            code: code.clone(),
            amount: *amount,
        })
        .collect();

    let (saved, failures) = repo.save_many_skip_invalid(&new).await.expect("import");
    let saved: Vec<(i64, String)> = saved.into_iter().map(|row| (row.id, row.code)).collect();
    check(&rows, &rejected, &saved, &failures);
    let queued = count(
        &db.pool(),
        "COUNT(DISTINCT record->>'id')",
        "autumn_repository_commit_hooks",
    )
    .await;
    let all = count(&db.pool(), "COUNT(*)", "autumn_repository_commit_hooks").await;
    assert_eq!(usize::try_from(queued).expect("fits"), saved.len());
    assert_eq!(all, queued);
    let transactions = transactions(&db.pool(), "ssi_queued").await;
    assert!(transactions < 130, "{transactions} transactions");
}
