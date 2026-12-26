//! `delete_many` on a repository with commit hooks, on Postgres.
//!
//! The commit hooks of a bulk delete are queued with one statement for each
//! 1,000 rows. Each deleted row still gets its own `after_delete_commit`, and a
//! `before_delete` veto still queues nothing.
//!
//! **Requires Docker** (testcontainers). Hook logs are process-wide, so each
//! test uses its own id range.

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use autumn_web::hooks::{MutationContext, MutationHooks};
use autumn_web::test::TestDb;
use autumn_web::{AutumnError, AutumnResult};
use diesel::connection::{Instrumentation, InstrumentationEvent};
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncConnection as _, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
use serde_json::json;

const COMMIT_HOOK_UP: &str = include_str!(
    "../../repository_commit_hook_migrations/20260515000000_create_repository_commit_hook_queue/up.sql"
);

/// The title that `before_delete` refuses to delete.
const KEEP: &str = "keep";

/// `(id, title)` of every `after_delete_commit` that ran.
static DELETED: Mutex<Vec<(i64, String)>> = Mutex::new(Vec::new());

diesel::table! {
    bdh_notes (id) {
        id -> Int8,
        title -> Text,
    }
}

#[autumn_web::model(table = "bdh_notes")]
pub struct BdhNote {
    #[id]
    pub id: i64,
    pub title: String,
}

#[derive(Clone, Default)]
pub struct BdhNoteHooks;

impl MutationHooks for BdhNoteHooks {
    type Model = BdhNote;
    type NewModel = NewBdhNote;
    type UpdateModel = UpdateBdhNote;

    async fn before_delete(
        &self,
        _ctx: &mut MutationContext,
        record: &BdhNote,
    ) -> AutumnResult<()> {
        if record.title == KEEP {
            return Err(AutumnError::bad_request_msg("this note stays"));
        }
        Ok(())
    }

    async fn after_delete_commit(
        &self,
        _ctx: &mut MutationContext,
        record: &BdhNote,
    ) -> AutumnResult<()> {
        DELETED
            .lock()
            .expect("log")
            .push((record.id, record.title.clone()));
        Ok(())
    }
}

#[autumn_web::repository(
    BdhNote,
    table = "bdh_notes",
    hooks = BdhNoteHooks,
    commit_hooks = true
)]
pub trait BdhNoteRepository {}

/// Every statement a connection starts.
#[derive(Clone, Default)]
struct StatementLog(Arc<Mutex<Vec<String>>>);

impl Instrumentation for StatementLog {
    fn on_connection_event(&mut self, event: InstrumentationEvent<'_>) {
        if let InstrumentationEvent::StartQuery { query, .. } = event {
            self.0.lock().expect("log").push(query.to_string());
        }
    }
}

impl StatementLog {
    /// The commit-hook `INSERT`s since the last call.
    fn take_enqueues(&self) -> usize {
        std::mem::take(&mut *self.0.lock().expect("log"))
            .iter()
            .filter(|sql| sql.starts_with("INSERT INTO autumn_repository_commit_hooks"))
            .count()
    }
}

#[derive(diesel::QueryableByName)]
struct CountRow {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

async fn count(pool: &Pool<AsyncPgConnection>, from: &str) -> i64 {
    let mut conn = pool.get().await.expect("checkout");
    diesel::sql_query(format!("SELECT COUNT(*) AS n FROM {from}"))
        .get_result::<CountRow>(&mut conn)
        .await
        .expect("count")
        .n
}

async fn setup(rows: &str) -> TestDb {
    let db = TestDb::new().await;
    let mut conn = db.pool().get().await.expect("checkout");
    conn.batch_execute(COMMIT_HOOK_UP)
        .await
        .expect("hook queue");
    conn.batch_execute(&format!(
        "CREATE TABLE bdh_notes (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL); \
         INSERT INTO bdh_notes (id, title) {rows}"
    ))
    .await
    .expect("notes");
    drop(conn);
    db
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn bulk_delete_queues_its_commit_hooks_in_batches_and_runs_each_once() {
    let db = setup("SELECT g, 'note ' || g FROM generate_series(1, 2203) g").await;
    // One connection, so the log sees every statement of the repository.
    let pool = Pool::builder(
        diesel_async::pooled_connection::AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            db.url(),
        ),
    )
    .max_size(1)
    .build()
    .expect("pool");
    let log = StatementLog::default();
    pool.get()
        .await
        .expect("checkout")
        .set_instrumentation(log.clone());
    let repo = PgBdhNoteRepository::with_pool_untracked(pool.clone());

    // 9,999 has no row, so it queues no hook.
    repo.delete_many(&[1, 2, 9_999]).await.expect("two rows");
    assert_eq!(log.take_enqueues(), 1, "2 rows");
    let ids: Vec<i64> = (3..=202).collect();
    repo.delete_many(&ids).await.expect("200 rows");
    assert_eq!(log.take_enqueues(), 1, "200 rows");
    let ids: Vec<i64> = (203..=2_203).collect();
    repo.delete_many(&ids).await.expect("2,001 rows");
    assert_eq!(log.take_enqueues(), 3, "2,001 rows, 1,000 for a statement");
    repo.delete_many(&[9_999]).await.expect("no rows");
    assert_eq!(log.take_enqueues(), 0, "nothing deleted");

    assert_eq!(count(&pool, "bdh_notes").await, 0);
    assert_eq!(count(&pool, "autumn_repository_commit_hooks").await, 2_203);

    // `delete_many` also woke this process's dispatcher, which may hold a row.
    for _ in 0..200 {
        autumn_web::test::drain_ready_repository_commit_hooks(&pool, usize::MAX).await;
        if count(
            &pool,
            "autumn_repository_commit_hooks WHERE status <> 'completed'",
        )
        .await
            == 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut deleted: Vec<_> = DELETED
        .lock()
        .expect("log")
        .iter()
        .filter(|(id, _)| (1..=2_203).contains(id))
        .cloned()
        .collect();
    deleted.sort_unstable();
    let expected: Vec<_> = (1..=2_203).map(|id| (id, format!("note {id}"))).collect();
    assert_eq!(deleted, expected, "one hook for each row, with its record");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_veto_in_a_later_batch_deletes_and_queues_nothing() {
    let db = setup(
        "SELECT g, CASE WHEN g = 11200 THEN 'keep' ELSE 'note' END \
         FROM generate_series(10001, 11200) g",
    )
    .await;
    let repo = PgBdhNoteRepository::with_pool_untracked(db.pool());
    let ids: Vec<i64> = (10_001..=11_200).collect();

    repo.delete_many(&ids)
        .await
        .expect_err("the last row stays");

    assert_eq!(count(&db.pool(), "bdh_notes").await, 1_200);
    assert_eq!(count(&db.pool(), "autumn_repository_commit_hooks").await, 0);
}

/// A retried idempotent request queues each hook once: the batch gives a row
/// the id that the single-row enqueue gives it, and skips ids that are there.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn batch_enqueue_keeps_the_ids_of_the_single_row_enqueue() {
    let db = setup("SELECT 20001, 'note'").await;
    let pool = db.pool();
    let mut conn = pool.get().await.expect("checkout");
    let context = json!({ "op": "delete" });
    let record = json!({ "id": 20001 });
    autumn_web::__private::enqueue_repository_commit_hook_on_conn(
        &mut conn,
        "test::batch_enqueue",
        "delete",
        Some("key"),
        Some("1"),
        &context,
        &record,
    )
    .await
    .expect("single");

    let batch: Vec<_> = ["0", "1", "2"]
        .map(|slot| {
            (
                Some("key".to_owned()),
                Some(slot.to_owned()),
                &context,
                &record,
            )
        })
        .into();
    for _attempt in 0..2 {
        autumn_web::__private::enqueue_repository_commit_hooks_bulk_on_conn(
            &mut conn,
            "test::batch_enqueue",
            "delete",
            &batch,
        )
        .await
        .expect("batch");
    }
    drop(conn);
    assert_eq!(count(&pool, "autumn_repository_commit_hooks").await, 3);
}
