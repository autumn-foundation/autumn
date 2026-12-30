//! Integration tests for the `position(...)` repository option (issue #1358):
//! `move_to`/`move_before`/`move_after`/`move_up`/`move_down` against a real
//! Postgres database, including the concurrent-reorder invariant the issue's
//! Success Metric calls for — "the position invariant... holds under a
//! concurrent-reorder property test".
//!
//! Run with:
//!
//!     cargo test -p autumn-web --test integration_tests position_repository -- --ignored --include-ignored

#![cfg(all(feature = "db", feature = "test-support"))]

use autumn_web::reexports::diesel::prelude::*;
use autumn_web::reexports::diesel_async::RunQueryDsl;
use autumn_web::test::TestDb;

mod schema {
    autumn_web::reexports::diesel::table! {
        position_tasks (id) {
            id -> Int8,
            title -> Text,
            rank -> Int8,
            board_id -> Int8,
        }
    }
}

use schema::position_tasks;

#[autumn_web::model(table = "position_tasks")]
pub struct PositionTask {
    #[id]
    pub id: i64,
    pub title: String,
    #[position]
    pub rank: i64,
    pub board_id: i64,
}

// Scoped to `board_id`: every test below picks its own `board_id` value so
// tests running in the shared container never share (and therefore never
// race on) a scope with each other.
#[autumn_web::repository(
    PositionTask,
    table = "position_tasks",
    position(column = "rank", scope = "board_id")
)]
pub trait PositionTaskRepository {}

static SETUP_CELL: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

async fn setup_table(db: &TestDb) {
    SETUP_CELL
        .get_or_init(|| async {
            db.execute_sql(
                "CREATE TABLE IF NOT EXISTS position_tasks (
                    id BIGSERIAL PRIMARY KEY,
                    title TEXT NOT NULL,
                    rank BIGINT NOT NULL,
                    board_id BIGINT NOT NULL
                )",
            )
            .await;
        })
        .await;
}

type Pool = autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
    autumn_web::RuntimeConnection,
>;

/// Seed `count` rows in `board_id`, with a dense `0..count` starting order,
/// returning their ids in that order (`ids[i]` is the row currently at
/// position `i`). Assumes `board_id` is not shared with any other test. Goes
/// straight through the pool (not the repository) since inserting a row with
/// a pre-chosen `rank` is exactly what `#[position]` excludes from `New*` —
/// production code never does this; only test seeding needs it.
async fn seed(pool: &Pool, board_id: i64, count: i64) -> Vec<i64> {
    let mut conn = pool.get().await.expect("checkout connection");
    let mut ids = Vec::with_capacity(usize::try_from(count).expect("count fits in usize"));
    for i in 0..count {
        let id: i64 = diesel::insert_into(position_tasks::table)
            .values((
                position_tasks::title.eq(format!("task-{i}")),
                position_tasks::rank.eq(i),
                position_tasks::board_id.eq(board_id),
            ))
            .returning(position_tasks::id)
            .get_result(&mut conn)
            .await
            .expect("seed insert");
        ids.push(id);
    }
    ids
}

/// Positions of every row in `board_id`, ordered by id (matching `seed`'s
/// insertion order) — `(id, rank)` pairs.
async fn ranks_by_id(pool: &Pool, board_id: i64) -> Vec<(i64, i64)> {
    let mut conn = pool.get().await.expect("checkout connection");
    position_tasks::table
        .filter(position_tasks::board_id.eq(board_id))
        .select((position_tasks::id, position_tasks::rank))
        .order(position_tasks::id.asc())
        .load(&mut conn)
        .await
        .expect("load ranks")
}

/// Rows in `board_id`, ordered by their current `rank` — the visible order a
/// reorderable list would render.
async fn ordered_titles(pool: &Pool, board_id: i64) -> Vec<String> {
    let mut conn = pool.get().await.expect("checkout connection");
    position_tasks::table
        .filter(position_tasks::board_id.eq(board_id))
        .select(position_tasks::title)
        .order(position_tasks::rank.asc())
        .load(&mut conn)
        .await
        .expect("load ordered titles")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn move_to_shifts_only_the_rows_between_source_and_destination() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_id = 1001;
    let ids = seed(&db.pool(), board_id, 5).await; // A B C D E at 0..4

    // Move A (index 0) to index 3: expect B C D A E.
    repo.move_to(ids[0], 3).await.expect("move_to");
    let titles = ordered_titles(&db.pool(), board_id).await;
    assert_eq!(
        titles,
        vec!["task-1", "task-2", "task-3", "task-0", "task-4"]
    );

    // Invariant: still a dense 0..4 permutation, no duplicates or gaps.
    let mut ranks: Vec<i64> = ranks_by_id(&db.pool(), board_id)
        .await
        .into_iter()
        .map(|(_, r)| r)
        .collect();
    ranks.sort_unstable();
    assert_eq!(ranks, vec![0, 1, 2, 3, 4]);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn move_to_clamps_out_of_range_targets() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_id = 1002;
    let ids = seed(&db.pool(), board_id, 3).await;

    repo.move_to(ids[0], 999)
        .await
        .expect("move_to clamps high");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-1", "task-2", "task-0"]
    );

    repo.move_to(ids[2], -50).await.expect("move_to clamps low");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-2", "task-1", "task-0"]
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn move_up_and_move_down_step_by_one() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_id = 1003;
    let ids = seed(&db.pool(), board_id, 3).await; // A B C

    repo.move_down(ids[0]).await.expect("move_down");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-1", "task-0", "task-2"]
    );

    repo.move_up(ids[0]).await.expect("move_up");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-0", "task-1", "task-2"]
    );

    // A no-op at the boundary rather than an error.
    repo.move_up(ids[0])
        .await
        .expect("move_up at start is a no-op");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-0", "task-1", "task-2"]
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn move_before_and_move_after_in_both_directions() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_id = 1004;
    let ids = seed(&db.pool(), board_id, 5).await; // A B C D E

    // Move E (last) after B: A B E C D.
    repo.move_after(ids[4], ids[1])
        .await
        .expect("move_after (moving up)");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-0", "task-1", "task-4", "task-2", "task-3"]
    );

    // Move B (now index 1) after D (now index 4): A E C D B.
    repo.move_after(ids[1], ids[3])
        .await
        .expect("move_after (moving down)");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-0", "task-4", "task-2", "task-3", "task-1"]
    );

    // Move B (now last) before E (now index 1): A B E C D.
    repo.move_before(ids[1], ids[4])
        .await
        .expect("move_before (moving up)");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-0", "task-1", "task-4", "task-2", "task-3"]
    );

    // Move A (index 0) before D (index 4): B E C A D.
    repo.move_before(ids[0], ids[3])
        .await
        .expect("move_before (moving down)");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-1", "task-4", "task-2", "task-0", "task-3"]
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn move_before_rejects_a_different_scope() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_a = seed(&db.pool(), 1005, 2).await;
    let board_b = seed(&db.pool(), 1006, 2).await;

    let err = repo
        .move_before(board_a[0], board_b[0])
        .await
        .expect_err("cross-scope move_before must be rejected");
    assert!(err.to_string().contains("scope"), "unexpected error: {err}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn moves_in_one_scope_never_affect_another_scope() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_a = seed(&db.pool(), 1007, 3).await;
    let _board_b = seed(&db.pool(), 1008, 3).await;

    repo.move_to(board_a[0], 2).await.expect("move in board A");

    assert_eq!(
        ordered_titles(&db.pool(), 1007).await,
        vec!["task-1", "task-2", "task-0"],
        "board A reordered"
    );
    assert_eq!(
        ordered_titles(&db.pool(), 1008).await,
        vec!["task-0", "task-1", "task-2"],
        "board B must be untouched by a move scoped to board A"
    );
}

/// The issue's Success Metric: "The position invariant — contiguous
/// `0..len-1` per scope — holds under a concurrent-reorder property test."
///
/// Spawns many concurrent `move_to`/`move_up`/`move_down` calls (from
/// separate tokio tasks, each with its own connection, genuinely
/// interleaved by Postgres — not serialized by test-harness transactional
/// isolation) against the same scope, then asserts the stored positions are
/// still an exact `0..len-1` permutation: no duplicate position, no gap,
/// regardless of the interleaving Postgres actually chose.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn concurrent_moves_never_produce_duplicate_or_gapped_positions() {
    const COUNT: i64 = 12;

    let db = TestDb::shared().await;
    setup_table(db).await;
    let board_id = 1009;
    let ids = seed(&db.pool(), board_id, COUNT).await;

    let mut handles = Vec::new();
    for round in 0_usize..40 {
        let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
        let ids = ids.clone();
        handles.push(tokio::spawn(async move {
            let id = ids[(round * 7 + 3) % ids.len()];
            match round % 3 {
                0 => {
                    let target = i64::try_from(round * 5).expect("fits i64") % COUNT;
                    repo.move_to(id, target).await
                }
                1 => repo.move_up(id).await,
                _ => repo.move_down(id).await,
            }
        }));
    }
    for handle in handles {
        handle
            .await
            .expect("task panicked")
            .expect("move_* must not error under concurrency");
    }

    let mut ranks: Vec<i64> = ranks_by_id(&db.pool(), board_id)
        .await
        .into_iter()
        .map(|(_, r)| r)
        .collect();
    ranks.sort_unstable();
    let expected: Vec<i64> = (0..COUNT).collect();
    assert_eq!(
        ranks, expected,
        "positions must remain an exact 0..len-1 permutation after concurrent moves \
         (no duplicates, no gaps), got: {ranks:?}"
    );
}

/// Write `ranks` to the rows of `ids`, in order, past the repository.
async fn set_ranks(pool: &Pool, ids: &[i64], ranks: &[i64]) {
    let mut conn = pool.get().await.expect("checkout connection");
    for (&id, &rank) in ids.iter().zip(ranks) {
        diesel::update(position_tasks::table.find(id))
            .set(position_tasks::rank.eq(rank))
            .execute(&mut conn)
            .await
            .expect("set rank");
    }
}

/// A move locks the rows it changes and no other row of the list, so a
/// transaction that holds another card does not hold the move back.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_move_does_not_wait_for_a_row_it_does_not_change() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_id = 1010;
    let ids = seed(&db.pool(), board_id, 6).await;

    let mut holder = db.pool().get().await.expect("checkout connection");
    diesel::sql_query("BEGIN")
        .execute(&mut holder)
        .await
        .expect("begin");
    diesel::sql_query(format!(
        "SELECT id FROM position_tasks WHERE id = {} FOR UPDATE",
        ids[5]
    ))
    .execute(&mut holder)
    .await
    .expect("hold the last row");

    let moved = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        repo.move_down(ids[0]).await?;
        repo.move_to(ids[0], 3).await?;
        repo.move_before(ids[0], ids[2]).await
    })
    .await;
    diesel::sql_query("ROLLBACK")
        .execute(&mut holder)
        .await
        .expect("rollback");
    moved
        .expect("the moves must not wait for the last row's lock")
        .expect("the moves succeed");
    assert_eq!(
        ordered_titles(&db.pool(), board_id).await,
        vec!["task-1", "task-0", "task-2", "task-3", "task-4", "task-5"]
    );
}

/// This table has no position triggers, so a delete does not take the list's
/// advisory lock. A move that waits on such a delete must see that the row is
/// gone and leave the other rows alone.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_move_of_a_row_deleted_meanwhile_is_not_found_and_shifts_nothing() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let board_id = 1011;
    let ids = seed(&db.pool(), board_id, 4).await;

    let mut deleter = db.pool().get().await.expect("checkout connection");
    diesel::sql_query("BEGIN")
        .execute(&mut deleter)
        .await
        .expect("begin");
    diesel::delete(position_tasks::table.find(ids[1]))
        .execute(&mut deleter)
        .await
        .expect("delete");
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let id = ids[1];
    let mover = tokio::spawn(async move { repo.move_to(id, 3).await });
    // Commit once the move waits on the deleted row.
    let mut watcher = db.pool().get().await.expect("checkout connection");
    let waiting = "SELECT 1 FROM pg_locks WHERE NOT granted AND locktype = 'transactionid'";
    for _ in 0..200 {
        let blocked = diesel::sql_query(waiting)
            .execute(&mut watcher)
            .await
            .expect("poll locks");
        if blocked > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    diesel::sql_query("COMMIT")
        .execute(&mut deleter)
        .await
        .expect("commit");

    let error = mover
        .await
        .expect("task panicked")
        .expect_err("the row is gone");
    assert!(error.to_string().contains("not found"), "{error}");
    assert_eq!(
        ranks_by_id(&db.pool(), board_id).await,
        vec![(ids[0], 0), (ids[2], 2), (ids[3], 3)],
        "a move that finds no row must not shift the others"
    );
}

/// Rows written past the triggers can leave gaps and duplicates. A move keeps
/// its meaning there: the target is clamped to the row count, and a second
/// row at the moved row's position does not move with it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_move_in_a_list_with_gaps_and_duplicates_changes_only_its_range() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let board_id = 1012;
    let ids = seed(&db.pool(), board_id, 5).await;
    let ranks = async || -> Vec<i64> {
        let rows = ranks_by_id(&db.pool(), board_id).await;
        rows.into_iter().map(|(_, rank)| rank).collect()
    };

    // A duplicate of the moved row's position, and a gap at 3.
    set_ranks(&db.pool(), &ids, &[1, 1, 2, 4, 9]).await;
    repo.move_to(ids[0], 4).await.expect("move toward the end");
    assert_eq!(ranks().await, vec![4, 1, 1, 3, 9]);

    set_ranks(&db.pool(), &ids, &[0, 2, 2, 5, 9]).await;
    repo.move_to(ids[2], 0)
        .await
        .expect("move toward the start");
    assert_eq!(ranks().await, vec![1, 2, 0, 5, 9]);

    // Five rows, so the last index is 4, whatever the largest position is.
    set_ranks(&db.pool(), &ids, &[0, 2, 3, 5, 9]).await;
    repo.move_to(ids[4], i64::MAX).await.expect("clamped");
    assert_eq!(ranks().await, vec![0, 2, 3, 6, 4]);
}

// ── A position over the whole table, on a soft-delete model ────────────────

mod soft_schema {
    autumn_web::reexports::diesel::table! {
        position_soft_tasks (id) {
            id -> Int8,
            title -> Text,
            rank -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}

use soft_schema::position_soft_tasks;

#[autumn_web::model(table = "position_soft_tasks")]
pub struct PositionSoftTask {
    #[id]
    pub id: i64,
    pub title: String,
    #[position]
    pub rank: i64,
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(
    PositionSoftTask,
    table = "position_soft_tasks",
    soft_delete,
    position(column = "rank")
)]
pub trait PositionSoftTaskRepository {}

/// An unscoped list counts, locks and shifts live rows only. A soft-deleted
/// row keeps its old position and cannot be moved or named as a neighbor.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn moves_on_an_unscoped_soft_delete_list_skip_deleted_rows() {
    let db = TestDb::shared().await;
    // The only test that uses this table.
    db.execute_sql("DROP TABLE IF EXISTS position_soft_tasks")
        .await;
    db.execute_sql(
        "CREATE TABLE position_soft_tasks (
            id BIGSERIAL PRIMARY KEY,
            title TEXT NOT NULL,
            rank BIGINT NOT NULL,
            deleted_at TIMESTAMP NULL
        )",
    )
    .await;
    // Two deleted rows hold positions the live rows took since.
    db.execute_sql(
        "INSERT INTO position_soft_tasks (id, title, rank, deleted_at) VALUES \
         (1, 'a', 0, NULL), (2, 'gone-1', 1, NOW()), (3, 'b', 1, NULL), \
         (4, 'gone-2', 2, NOW()), (5, 'c', 2, NULL), (6, 'd', 3, NULL)",
    )
    .await;
    let repo = PgPositionSoftTaskRepository::with_pool_untracked(db.pool());
    let ranks = async || -> Vec<(i64, i64)> {
        let mut conn = db.pool().get().await.expect("checkout connection");
        position_soft_tasks::table
            .select((position_soft_tasks::id, position_soft_tasks::rank))
            .order(position_soft_tasks::id.asc())
            .load(&mut conn)
            .await
            .expect("load ranks")
    };

    // Four live rows, so the end of the list is 3.
    repo.move_to(1, 99).await.expect("to the end");
    assert_eq!(
        ranks().await,
        vec![(1, 3), (2, 1), (3, 0), (4, 2), (5, 1), (6, 2)]
    );
    repo.move_before(6, 3).await.expect("before b");
    assert_eq!(
        ranks().await,
        vec![(1, 3), (2, 1), (3, 1), (4, 2), (5, 2), (6, 0)]
    );
    repo.move_down(1).await.expect("already last");
    let before = ranks().await;
    let gone = repo.move_up(2).await.expect_err("a deleted row");
    assert!(gone.to_string().contains("not found"), "{gone}");
    let neighbor = repo.move_after(1, 4).await.expect_err("deleted neighbor");
    assert!(neighbor.to_string().contains("scope"), "{neighbor}");
    assert_eq!(ranks().await, before, "a refused move changes nothing");
}

// ── Insert-assign trigger concurrency (a separate, trigger-backed table) ───
//
// The tests above seed rows with an explicit `rank` (bypassing the insert
// trigger entirely, since a hand-declared test schema has no migration to
// install one) to isolate `move_*`'s own locking. This table instead
// installs the real trigger SQL `position_triggers_up_sql_for` generates
// (mirrored by hand here — `autumn` cannot depend on `autumn-cli`), so a
// concurrent-*insert* property test exercises the actual insert-time
// assignment path, including the `pg_advisory_xact_lock` fix for the race
// two concurrent `BEFORE INSERT` triggers' un-locked `SELECT MAX(position)`
// reads would otherwise hit (see `autumn-cli`'s `position_triggers_up_sql_for`
// doc comment).

mod triggered_schema {
    autumn_web::reexports::diesel::table! {
        position_triggered_tasks (id) {
            id -> Int8,
            title -> Text,
            rank -> Int8,
            board_id -> Int8,
        }
    }
}

use triggered_schema::position_triggered_tasks;

#[autumn_web::model(table = "position_triggered_tasks")]
pub struct PositionTriggeredTask {
    #[id]
    pub id: i64,
    pub title: String,
    #[position]
    pub rank: i64,
    pub board_id: i64,
}

#[autumn_web::repository(
    PositionTriggeredTask,
    table = "position_triggered_tasks",
    position(column = "rank", scope = "board_id")
)]
pub trait PositionTriggeredTaskRepository {}

static TRIGGERED_SETUP_CELL: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

#[allow(clippy::too_many_lines)]
async fn setup_triggered_table(db: &TestDb) {
    TRIGGERED_SETUP_CELL
        .get_or_init(|| async {
            db.execute_sql(
                "CREATE TABLE IF NOT EXISTS position_triggered_tasks (
                    id BIGSERIAL PRIMARY KEY,
                    title TEXT NOT NULL,
                    rank BIGINT NOT NULL DEFAULT 0,
                    board_id BIGINT NOT NULL,
                    epic_id BIGINT
                )",
            )
            .await;
            db.execute_sql(
                "CREATE OR REPLACE FUNCTION position_triggered_tasks_rank_assign() \
                 RETURNS TRIGGER AS $$
                 BEGIN
                   PERFORM pg_advisory_xact_lock(
                       hashtext('position_triggered_tasks_rank_assign'),
                       hashtext(NEW.\"board_id\"::text)
                   );
                   NEW.\"rank\" := COALESCE(
                       (SELECT MAX(\"rank\") + 1 FROM \"position_triggered_tasks\" \
                        WHERE \"board_id\" = NEW.\"board_id\"),
                       0
                   );
                   RETURN NEW;
                 END;
                 $$ LANGUAGE plpgsql;",
            )
            .await;
            db.execute_sql(
                "DROP TRIGGER IF EXISTS position_triggered_tasks_rank_assign_trg \
                 ON \"position_triggered_tasks\";",
            )
            .await;
            db.execute_sql(
                "CREATE TRIGGER position_triggered_tasks_rank_assign_trg \
                 BEFORE INSERT ON \"position_triggered_tasks\" \
                 FOR EACH ROW EXECUTE FUNCTION position_triggered_tasks_rank_assign();",
            )
            .await;
            // Mirrors `position_triggers_up_sql_for`'s Postgres delete-compact
            // trigger exactly, including taking the *same* advisory lock key
            // as the assign trigger above — the two must fully serialize
            // against each other, not just against their own kind, or a
            // concurrent insert's unlocked `MAX(rank)` read can race a
            // compaction shift and leave a gap (see
            // `concurrent_insert_and_delete_never_leave_a_gap` below).
            db.execute_sql(
                "CREATE OR REPLACE FUNCTION position_triggered_tasks_rank_compact() \
                 RETURNS TRIGGER AS $$
                 DECLARE
                   autumn_gap RECORD;
                 BEGIN
                   FOR autumn_gap IN SELECT \"board_id\" AS list, MIN(\"rank\") AS first \
                       FROM autumn_removed GROUP BY \"board_id\" \
                       ORDER BY hashtext(\"board_id\"::text), \"board_id\" LOOP
                     PERFORM pg_advisory_xact_lock(
                         hashtext('position_triggered_tasks_rank_assign'),
                         hashtext(autumn_gap.list::text)
                     );
                     UPDATE \"position_triggered_tasks\" SET \"rank\" = autumn_kept.place FROM (
                       SELECT id, autumn_gap.first + ROW_NUMBER() OVER (ORDER BY \"rank\", id) - 1 \
                           AS place
                       FROM \"position_triggered_tasks\"
                       WHERE \"board_id\" = autumn_gap.list AND \"rank\" >= autumn_gap.first
                     ) AS autumn_kept
                     WHERE \"position_triggered_tasks\".id = autumn_kept.id \
                       AND \"position_triggered_tasks\".\"rank\" <> autumn_kept.place;
                   END LOOP;
                   RETURN NULL;
                 END;
                 $$ LANGUAGE plpgsql;",
            )
            .await;
            db.execute_sql(
                "DROP TRIGGER IF EXISTS position_triggered_tasks_rank_compact_trg \
                 ON \"position_triggered_tasks\";",
            )
            .await;
            db.execute_sql(
                "CREATE TRIGGER position_triggered_tasks_rank_compact_trg \
                 AFTER DELETE ON \"position_triggered_tasks\" \
                 REFERENCING OLD TABLE AS autumn_removed \
                 FOR EACH STATEMENT EXECUTE FUNCTION position_triggered_tasks_rank_compact();",
            )
            .await;
            // Mirrors `position_triggers_up_sql_for`'s Postgres `rescope`
            // trigger exactly (Codex review finding for issue #1358): an
            // ordinary `UPDATE` reassigning `board_id` must compact the old
            // board's gap and append the row to the end of the new board,
            // or moving a task to another board breaks the contiguous
            // invariant (see `scope_reassignment_via_update_compacts_old_and_appends_to_new`
            // below).
            db.execute_sql(
                "CREATE OR REPLACE FUNCTION position_triggered_tasks_rank_rescope() \
                 RETURNS TRIGGER AS $$
                 BEGIN
                   IF hashtext(OLD.\"board_id\"::text) <= hashtext(NEW.\"board_id\"::text) THEN
                     PERFORM pg_advisory_xact_lock(
                         hashtext('position_triggered_tasks_rank_assign'), hashtext(OLD.\"board_id\"::text)
                     );
                     PERFORM pg_advisory_xact_lock(
                         hashtext('position_triggered_tasks_rank_assign'), hashtext(NEW.\"board_id\"::text)
                     );
                   ELSE
                     PERFORM pg_advisory_xact_lock(
                         hashtext('position_triggered_tasks_rank_assign'), hashtext(NEW.\"board_id\"::text)
                     );
                     PERFORM pg_advisory_xact_lock(
                         hashtext('position_triggered_tasks_rank_assign'), hashtext(OLD.\"board_id\"::text)
                     );
                   END IF;
                   UPDATE \"position_triggered_tasks\" SET \"rank\" = \"rank\" - 1 \
                   WHERE \"board_id\" = OLD.\"board_id\" AND \"rank\" > OLD.\"rank\";
                   NEW.\"rank\" := COALESCE(
                       (SELECT MAX(\"rank\") + 1 FROM \"position_triggered_tasks\" \
                        WHERE \"board_id\" = NEW.\"board_id\"),
                       0
                   );
                   RETURN NEW;
                 END;
                 $$ LANGUAGE plpgsql;",
            )
            .await;
            db.execute_sql(
                "DROP TRIGGER IF EXISTS position_triggered_tasks_rank_rescope_trg \
                 ON \"position_triggered_tasks\";",
            )
            .await;
            db.execute_sql(
                "CREATE TRIGGER position_triggered_tasks_rank_rescope_trg \
                 BEFORE UPDATE OF \"board_id\" ON \"position_triggered_tasks\" \
                 FOR EACH ROW WHEN (NEW.\"board_id\" IS DISTINCT FROM OLD.\"board_id\") \
                 EXECUTE FUNCTION position_triggered_tasks_rank_rescope();",
            )
            .await;
        })
        .await;
}

async fn triggered_ranks(pool: &Pool, board_id: i64) -> Vec<i64> {
    let mut conn = pool.get().await.expect("checkout connection");
    position_triggered_tasks::table
        .filter(position_triggered_tasks::board_id.eq(board_id))
        .select(position_triggered_tasks::rank)
        .load(&mut conn)
        .await
        .expect("load ranks")
}

/// Regression for the concurrent-insert race the review round for issue
/// #1358 caught: without the advisory lock, two `BEFORE INSERT` triggers
/// racing on the same scope could both read the same `MAX(rank)` (a plain,
/// unlocked read) and be assigned the same value. Spawns many concurrent
/// inserts into one scope, from separate connections, and asserts the
/// stored positions are an exact `0..len-1` permutation — no duplicates, no
/// gaps — regardless of how Postgres interleaved them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn concurrent_inserts_never_produce_duplicate_or_gapped_positions() {
    const N: usize = 30;

    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    let board_id = 2001;

    let mut handles = Vec::new();
    for i in 0..N {
        let pool = db.pool();
        handles.push(tokio::spawn(async move {
            let mut conn = pool.get().await.expect("checkout connection");
            diesel::insert_into(position_triggered_tasks::table)
                .values((
                    position_triggered_tasks::title.eq(format!("concurrent-{i}")),
                    position_triggered_tasks::board_id.eq(board_id),
                ))
                .execute(&mut conn)
                .await
        }));
    }
    for handle in handles {
        handle
            .await
            .expect("task panicked")
            .expect("concurrent insert must not error");
    }

    let mut ranks = triggered_ranks(&db.pool(), board_id).await;
    ranks.sort_unstable();
    let expected: Vec<i64> = (0..i64::try_from(N).expect("fits i64")).collect();
    assert_eq!(
        ranks, expected,
        "concurrent inserts into the same scope must still produce an exact 0..len-1 \
         permutation (no duplicates, no gaps), got: {ranks:?}"
    );
}

/// Regression for the same race's cross-operation form: a concurrent insert
/// and a concurrent delete (of an unrelated row) on the same scope must not
/// leave a gap — the insert-assign and delete-compact triggers share the
/// same advisory lock key specifically so they fully serialize against each
/// other, not just against their own kind.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn concurrent_insert_and_delete_never_leave_a_gap() {
    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    let board_id = 2002;

    // Seed 5 rows (0..4) through the real trigger, then delete the middle one
    // and insert a new one concurrently.
    let mut seeded_ids = Vec::new();
    for i in 0..5 {
        let mut conn = db.pool().get().await.expect("checkout connection");
        let id: i64 = diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("seed-{i}")),
                position_triggered_tasks::board_id.eq(board_id),
            ))
            .returning(position_triggered_tasks::id)
            .get_result(&mut conn)
            .await
            .expect("seed insert");
        seeded_ids.push(id);
    }
    let delete_id = seeded_ids[2]; // currently at rank 2

    let delete_pool = db.pool();
    let delete_task = tokio::spawn(async move {
        let mut conn = delete_pool.get().await.expect("checkout connection");
        diesel::delete(position_triggered_tasks::table.find(delete_id))
            .execute(&mut conn)
            .await
    });
    let insert_pool = db.pool();
    let insert_task = tokio::spawn(async move {
        let mut conn = insert_pool.get().await.expect("checkout connection");
        diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq("concurrent-new"),
                position_triggered_tasks::board_id.eq(board_id),
            ))
            .execute(&mut conn)
            .await
    });
    delete_task
        .await
        .expect("task panicked")
        .expect("delete must not error");
    insert_task
        .await
        .expect("task panicked")
        .expect("insert must not error");

    let mut ranks = triggered_ranks(&db.pool(), board_id).await;
    ranks.sort_unstable();
    // 5 seeded - 1 deleted + 1 inserted = 5 rows, still contiguous 0..4.
    assert_eq!(
        ranks,
        vec![0, 1, 2, 3, 4],
        "a concurrent insert and delete on the same scope must not leave a gap: {ranks:?}"
    );
}

/// Regression for the deadlock the adversarial review round for issue #1358
/// caught: `move_to`'s `SELECT ... FOR UPDATE ORDER BY id` locks every row in
/// the scope in a *fixed id order*, but the delete-compact trigger's
/// `UPDATE ... WHERE rank > $1` can lock the same rows via an index scan on
/// `rank`, i.e. **not** in `id` order — so a concurrent `move_to` and delete
/// on the same scope could lock rows in opposite orders and hit a genuine
/// Postgres deadlock (error `40P01`, surfaced as a `500`). The fix has
/// `move_to` take the same `pg_advisory_xact_lock` the triggers take, before
/// its row-locking `SELECT`, so the two fully serialize instead of racing for
/// row locks at all. Runs many rounds of a concurrent `move_to` + delete/
/// re-insert pair on one scope through the real trigger-backed repository —
/// deadlocked, either task would return `Err`, so asserting both succeed
/// every round is itself the regression check; the final contiguous-
/// permutation assertion additionally confirms the shared lock didn't trade
/// deadlock-freedom for a correctness gap.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn concurrent_move_to_and_delete_never_deadlock() {
    const COUNT: usize = 6;

    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    let board_id = 2003;

    let mut ids = Vec::with_capacity(COUNT);
    for i in 0..COUNT {
        let mut conn = db.pool().get().await.expect("checkout connection");
        let id: i64 = diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("seed-{i}")),
                position_triggered_tasks::board_id.eq(board_id),
            ))
            .returning(position_triggered_tasks::id)
            .get_result(&mut conn)
            .await
            .expect("seed insert");
        ids.push(id);
    }

    for round in 0_usize..20 {
        let move_idx = round % ids.len();
        let move_id = ids[move_idx];
        // Never move and delete the *same* row in one round: if the delete
        // commits first, `move_to`'s locked-set lookup for `move_id` would
        // legitimately 404 — a test-harness race, not the deadlock this test
        // exists to catch.
        let mut delete_idx = (round * 3 + 1) % ids.len();
        if delete_idx == move_idx {
            delete_idx = (delete_idx + 1) % ids.len();
        }
        let delete_id = ids[delete_idx];

        let move_repo = PgPositionTriggeredTaskRepository::with_pool_untracked(db.pool());
        let target =
            i64::try_from(round * 5).expect("fits i64") % i64::try_from(COUNT).expect("fits i64");
        let move_task = tokio::spawn(async move { move_repo.move_to(move_id, target).await });

        let delete_pool = db.pool();
        let delete_task = tokio::spawn(async move {
            let mut conn = delete_pool.get().await.expect("checkout connection");
            diesel::delete(position_triggered_tasks::table.find(delete_id))
                .execute(&mut conn)
                .await
        });

        move_task
            .await
            .expect("move_to task panicked")
            .expect("move_to must not deadlock or otherwise error");
        delete_task
            .await
            .expect("delete task panicked")
            .expect("delete must not deadlock or otherwise error");

        // Re-insert a replacement so the scope's row count (and therefore
        // every later round's `target`/`delete_idx` arithmetic) stays
        // stable across rounds.
        let mut conn = db.pool().get().await.expect("checkout connection");
        let new_id: i64 = diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("round-{round}")),
                position_triggered_tasks::board_id.eq(board_id),
            ))
            .returning(position_triggered_tasks::id)
            .get_result(&mut conn)
            .await
            .expect("replacement insert");
        ids[delete_idx] = new_id;
    }

    let mut ranks = triggered_ranks(&db.pool(), board_id).await;
    ranks.sort_unstable();
    let expected: Vec<i64> = (0..i64::try_from(COUNT).expect("fits i64")).collect();
    assert_eq!(
        ranks, expected,
        "positions must remain an exact 0..len-1 permutation after concurrent move_to + \
         delete/re-insert rounds (no duplicates, no gaps), got: {ranks:?}"
    );
}

/// A delete holds its row lock while a move holds the list's advisory lock.
/// The move must give way: a caller's plain delete has no retry.
///
/// The row lock comes first in a transaction of its own, so the two always
/// meet. `deadlock_timeout` is below the default of the move's session, so
/// Postgres picks the delete as the victim if the move does not give way.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_move_gives_way_to_a_delete_that_holds_its_row() {
    use autumn_web::reexports::diesel::sql_types::BigInt;

    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    let board_id = 2050;
    let mut conn = db.pool().get().await.expect("checkout connection");
    let mut ids: Vec<i64> = Vec::new();
    for i in 0..4 {
        ids.push(
            diesel::insert_into(position_triggered_tasks::table)
                .values((
                    position_triggered_tasks::title.eq(format!("seed-{i}")),
                    position_triggered_tasks::board_id.eq(board_id),
                ))
                .returning(position_triggered_tasks::id)
                .get_result(&mut conn)
                .await
                .expect("seed insert"),
        );
    }

    // In the range of the move: a move locks no other row of the list.
    let deleted = ids[2];
    for sql in ["BEGIN", "SET LOCAL deadlock_timeout = '500ms'"] {
        diesel::sql_query(sql)
            .execute(&mut conn)
            .await
            .expect("begin the delete transaction");
    }
    diesel::sql_query("SELECT id FROM position_triggered_tasks WHERE id = $1 FOR UPDATE")
        .bind::<BigInt, _>(deleted)
        .execute(&mut conn)
        .await
        .expect("lock the row");
    let repo = PgPositionTriggeredTaskRepository::with_pool_untracked(db.pool());
    let moved = ids[0];
    let move_task = tokio::spawn(async move { repo.move_to(moved, 2).await });

    // Time for the move to reach the locked row, and less than its retries
    // take. No lock shows this state, because the move does not wait.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    diesel::delete(position_triggered_tasks::table.find(deleted))
        .execute(&mut conn)
        .await
        .expect("the delete must not be the deadlock victim");
    diesel::sql_query("COMMIT")
        .execute(&mut conn)
        .await
        .expect("commit the delete");
    move_task
        .await
        .expect("move task panicked")
        .expect("the move succeeds after the delete");

    let mut ranks = triggered_ranks(&db.pool(), board_id).await;
    ranks.sort_unstable();
    assert_eq!(ranks, [0, 1, 2]);
}

/// A row lock that outlasts every retry delays the move. It does not
/// fail it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_move_waits_for_a_row_that_is_locked_for_long() {
    let db = TestDb::shared().await;
    setup_table(db).await;
    let ids = seed(&db.pool(), 1050, 3).await;

    let mut conn = db.pool().get().await.expect("checkout connection");
    for sql in [
        "BEGIN".to_owned(),
        format!(
            "SELECT id FROM position_tasks WHERE id = {} FOR UPDATE",
            ids[2]
        ),
    ] {
        diesel::sql_query(sql)
            .execute(&mut conn)
            .await
            .expect("lock the row");
    }
    let repo = PgPositionTaskRepository::with_pool_untracked(db.pool());
    let moved = ids[0];
    let move_task = tokio::spawn(async move { repo.move_to(moved, 2).await });
    // Longer than the 50 retries of 20 ms.
    tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
    assert!(!move_task.is_finished(), "the move waits for the row");
    diesel::sql_query("COMMIT")
        .execute(&mut conn)
        .await
        .expect("release the row");
    move_task
        .await
        .expect("move task panicked")
        .expect("the move succeeds after the lock is released");
    assert_eq!(
        ranks_by_id(&db.pool(), 1050).await,
        [(ids[0], 2), (ids[1], 0), (ids[2], 1)]
    );
}

/// Regression for a Codex review finding on issue #1358: an ordinary
/// `UPDATE` reassigning a scoped row's scope FK (e.g. dragging a Kanban
/// card to a different board via `board_id`) is not itself a `move_to`
/// call, an insert, or a delete — nothing else in the generated code path
/// would have compacted the row's old board or assigned it a fresh
/// position in the new one. Seeds two boards through the real trigger,
/// moves the middle row of board A to board B via a plain `diesel::update`,
/// and asserts: board A compacts (no gap where the row used to be) and
/// board B appends the row at the end (no duplicate position).
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scope_reassignment_via_update_compacts_old_and_appends_to_new() {
    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    let board_a = 2004;
    let board_b = 2005;

    let mut a_ids = Vec::new();
    for i in 0..5 {
        let mut conn = db.pool().get().await.expect("checkout connection");
        let id: i64 = diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("a-{i}")),
                position_triggered_tasks::board_id.eq(board_a),
            ))
            .returning(position_triggered_tasks::id)
            .get_result(&mut conn)
            .await
            .expect("seed board a");
        a_ids.push(id);
    }
    for i in 0..3 {
        let mut conn = db.pool().get().await.expect("checkout connection");
        diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("b-{i}")),
                position_triggered_tasks::board_id.eq(board_b),
            ))
            .execute(&mut conn)
            .await
            .expect("seed board b");
    }

    let moved_id = a_ids[2]; // currently rank 2 in board A
    let mut conn = db.pool().get().await.expect("checkout connection");
    diesel::update(position_triggered_tasks::table.find(moved_id))
        .set(position_triggered_tasks::board_id.eq(board_b))
        .execute(&mut conn)
        .await
        .expect("reassign board_id must not error");

    let mut a_ranks = triggered_ranks(&db.pool(), board_a).await;
    a_ranks.sort_unstable();
    assert_eq!(
        a_ranks,
        vec![0, 1, 2, 3],
        "board A must compact to a contiguous 0..3 permutation after the row left: {a_ranks:?}"
    );

    let mut b_ranks = triggered_ranks(&db.pool(), board_b).await;
    b_ranks.sort_unstable();
    assert_eq!(
        b_ranks,
        vec![0, 1, 2, 3],
        "board B must have the moved row appended at the end (no duplicate rank): {b_ranks:?}"
    );
    let moved_rank: i64 = position_triggered_tasks::table
        .find(moved_id)
        .select(position_triggered_tasks::rank)
        .first(&mut conn)
        .await
        .expect("load moved row's rank");
    assert_eq!(
        moved_rank, 3,
        "the moved row must land at the END of board B's sequence, not overwrite an \
         existing rank"
    );
}

/// Regression for issue #2240: `upsert_many` sends one
/// `INSERT ... ON CONFLICT (id) DO UPDATE SET ...` per chunk. Before the fix,
/// a changeset that reassigns several same-scope rows' `board_id` in one
/// `upsert_many` call put them all in that one statement, and the `rescope`
/// trigger's per-row `OLD.rank` read could see another row's already-shifted
/// rank instead of its own pre-statement value -- corrupting the compact/
/// append math. `upsert_many` must now force single-row chunks for a
/// `position(...)` repository (mirroring the `delete_many`/`update_many`
/// fix), so each reassignment runs as its own statement.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn upsert_many_scope_reassignment_of_multiple_rows_stays_contiguous() {
    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    let repo = PgPositionTriggeredTaskRepository::with_pool_untracked(db.pool());
    let board_a = 2006;
    let board_b = 2007;

    // Seed board A with 5 rows (ranks 0..4) and board B with 2 rows (ranks
    // 0..1), both through the real BEFORE INSERT assign trigger.
    let mut a_ids = Vec::new();
    for i in 0..5 {
        let mut conn = db.pool().get().await.expect("checkout connection");
        let id: i64 = diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("a-{i}")),
                position_triggered_tasks::board_id.eq(board_a),
            ))
            .returning(position_triggered_tasks::id)
            .get_result(&mut conn)
            .await
            .expect("seed board a");
        a_ids.push(id);
    }
    for i in 0..2 {
        let mut conn = db.pool().get().await.expect("checkout connection");
        diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("b-{i}")),
                position_triggered_tasks::board_id.eq(board_b),
            ))
            .execute(&mut conn)
            .await
            .expect("seed board b");
    }

    // Move 3 of board A's 5 rows (ranks 1, 2, 3) to board B in a single
    // upsert_many call -- the exact shape the fix must chunk to single rows.
    let mut moved = Vec::new();
    for &id in &a_ids[1..4] {
        let mut record = repo
            .find_by_id(id)
            .await
            .expect("find_by_id must not error")
            .expect("seeded row must exist");
        record.board_id = board_b;
        moved.push(record);
    }
    repo.upsert_many(&moved)
        .await
        .expect("upsert_many must not error");

    let mut a_ranks = triggered_ranks(&db.pool(), board_a).await;
    a_ranks.sort_unstable();
    assert_eq!(
        a_ranks,
        vec![0, 1],
        "board A must compact to a contiguous 0..1 permutation after 3 rows left: {a_ranks:?}"
    );

    let mut b_ranks = triggered_ranks(&db.pool(), board_b).await;
    b_ranks.sort_unstable();
    assert_eq!(
        b_ranks,
        vec![0, 1, 2, 3, 4],
        "board B must end up with an exact 0..4 permutation (no duplicates, no gaps) after \
         gaining 3 rows in one upsert_many call: {b_ranks:?}"
    );
}

// ── `position(...)` with a dependent cascade (issue #2427) ──────────────────
//
// A move never deletes a row, so `position(...)` and `dependent(...)` do not
// interact. These tests cover the three places they could:
//
// - a positioned parent, with the cascade declared on the model;
// - a positioned parent, with the cascade declared on the repository;
// - a positioned child, whose rows `destroy` deletes one at a time and
//   `delete_all` deletes in one statement (issue #4300).

mod cascade_schema {
    autumn_web::reexports::diesel::table! {
        position_cards (id) {
            id -> Int8,
            title -> Text,
            rank -> Int8,
            board_id -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        position_notes (id) {
            id -> Int8,
            card_id -> Int8,
            body -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        position_boards (id) {
            id -> Int8,
            title -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        position_epics (id) {
            id -> Int8,
            title -> Text,
        }
    }
}

use cascade_schema::{position_boards, position_cards, position_epics, position_notes};

#[autumn_web::model(table = "position_cards")]
#[has_many(PositionNote, fk = "card_id", dependent = destroy)]
pub struct PositionCard {
    #[id]
    pub id: i64,
    pub title: String,
    #[position]
    pub rank: i64,
    pub board_id: i64,
}

#[autumn_web::repository(
    PositionCard,
    table = "position_cards",
    position(column = "rank", scope = "board_id")
)]
pub trait PositionCardRepository {}

#[autumn_web::model(table = "position_cards")]
pub struct PositionCardAttr {
    #[id]
    pub id: i64,
    pub title: String,
    #[position]
    pub rank: i64,
    pub board_id: i64,
}

#[autumn_web::repository(
    PositionCardAttr,
    table = "position_cards",
    position(column = "rank", scope = "board_id"),
    dependent(PgPositionNoteRepository, fk = "card_id", on_delete = destroy)
)]
pub trait PositionCardAttrRepository {}

#[autumn_web::model(table = "position_notes")]
pub struct PositionNote {
    #[id]
    pub id: i64,
    pub card_id: i64,
    pub body: String,
}

#[autumn_web::repository(PositionNote, table = "position_notes")]
pub trait PositionNoteRepository {}

#[autumn_web::model(table = "position_boards")]
#[has_many(PositionTriggeredTask, fk = "board_id", dependent = destroy)]
pub struct PositionBoard {
    #[id]
    pub id: i64,
    pub title: String,
}

#[autumn_web::repository(PositionBoard, table = "position_boards")]
pub trait PositionBoardRepository {}

/// An epic owns cards across the lists of several boards.
#[autumn_web::model(table = "position_epics")]
pub struct PositionEpic {
    #[id]
    pub id: i64,
    pub title: String,
}

#[autumn_web::repository(
    PositionEpic,
    table = "position_epics",
    dependent(
        PgPositionTriggeredTaskRepository,
        fk = "epic_id",
        on_delete = delete_all
    )
)]
pub trait PositionEpicRepository {}

static CASCADE_SETUP_CELL: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

async fn setup_cascade_tables(db: &TestDb) {
    CASCADE_SETUP_CELL
        .get_or_init(|| async {
            for sql in [
                "CREATE TABLE IF NOT EXISTS position_cards (
                    id BIGSERIAL PRIMARY KEY,
                    title TEXT NOT NULL,
                    rank BIGINT NOT NULL,
                    board_id BIGINT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS position_notes (
                    id BIGSERIAL PRIMARY KEY,
                    card_id BIGINT NOT NULL REFERENCES position_cards(id),
                    body TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS position_boards (
                    id BIGSERIAL PRIMARY KEY,
                    title TEXT NOT NULL
                )",
                "CREATE TABLE IF NOT EXISTS position_epics (
                    id BIGSERIAL PRIMARY KEY,
                    title TEXT NOT NULL
                )",
            ] {
                db.execute_sql(sql).await;
            }
        })
        .await;
}

async fn seed_card_with_note(pool: &Pool, board_id: i64, rank: i64) -> i64 {
    let mut conn = pool.get().await.expect("checkout connection");
    let card_id: i64 = diesel::insert_into(position_cards::table)
        .values((
            position_cards::title.eq("card"),
            position_cards::rank.eq(rank),
            position_cards::board_id.eq(board_id),
        ))
        .returning(position_cards::id)
        .get_result(&mut conn)
        .await
        .expect("seed card");
    diesel::insert_into(position_notes::table)
        .values((
            position_notes::card_id.eq(card_id),
            position_notes::body.eq("note"),
        ))
        .execute(&mut conn)
        .await
        .expect("seed note");
    card_id
}

async fn count_notes(pool: &Pool, card_id: i64) -> i64 {
    let mut conn = pool.get().await.expect("checkout connection");
    position_notes::table
        .filter(position_notes::card_id.eq(card_id))
        .count()
        .get_result(&mut conn)
        .await
        .expect("count notes")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn positioned_parent_with_a_model_declared_cascade_deletes_its_children() {
    let db = TestDb::shared().await;
    setup_cascade_tables(db).await;
    let card_id = seed_card_with_note(&db.pool(), 3001, 0).await;

    let repo = PgPositionCardRepository::with_pool_untracked(db.pool());
    repo.delete_by_id(card_id).await.expect("delete");
    assert_eq!(count_notes(&db.pool(), card_id).await, 0);
    assert!(
        repo.find_by_id(card_id).await.expect("find").is_none(),
        "the card must be gone"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn positioned_parent_with_a_repository_cascade_deletes_its_children() {
    let db = TestDb::shared().await;
    setup_cascade_tables(db).await;
    let ids = [
        seed_card_with_note(&db.pool(), 3002, 0).await,
        seed_card_with_note(&db.pool(), 3002, 1).await,
    ];

    let repo = PgPositionCardAttrRepository::with_pool_untracked(db.pool());
    repo.delete_many(&ids).await.expect("delete_many");
    for id in ids {
        assert_eq!(count_notes(&db.pool(), id).await, 0);
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn cascade_destroying_positioned_children_keeps_other_scopes_contiguous() {
    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    setup_cascade_tables(db).await;
    let (doomed, kept) = (3003, 3004);
    seed_triggered(&db.pool(), doomed, 4).await;
    seed_triggered(&db.pool(), kept, 3).await;
    db.execute_sql(&format!(
        "INSERT INTO position_boards (id, title) VALUES ({doomed}, 'doomed') \
         ON CONFLICT (id) DO NOTHING"
    ))
    .await;

    let repo = PgPositionBoardRepository::with_pool_untracked(db.pool());
    repo.delete_by_id(doomed).await.expect("cascade delete");

    assert!(triggered_ranks(&db.pool(), doomed).await.is_empty());
    let mut kept_ranks = triggered_ranks(&db.pool(), kept).await;
    kept_ranks.sort_unstable();
    assert_eq!(kept_ranks, vec![0, 1, 2], "other scope stays 0..n-1");
}

/// Issue #4300: `delete_all` removes the children in one statement. The rows
/// that stay in each list must close up, so that a one-step move is visible.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn cascade_delete_all_of_positioned_children_leaves_no_gap() {
    let db = TestDb::shared().await;
    setup_triggered_table(db).await;
    setup_cascade_tables(db).await;
    let (first, second) = (3005, 3006);
    let (doomed, kept) = (3007, 3008);
    db.execute_sql(&format!(
        "INSERT INTO position_epics (id, title) VALUES ({doomed}, 'Login'), ({kept}, 'Billing')"
    ))
    .await;
    db.execute_sql(&format!(
        "INSERT INTO position_triggered_tasks (title, board_id, epic_id) VALUES
         ('A', {first}, {kept}), ('B', {first}, {doomed}), ('C', {first}, {doomed}),
         ('D', {first}, {kept}),
         ('X', {second}, {doomed}), ('Y', {second}, {doomed}), ('Z', {second}, {kept})"
    ))
    .await;

    PgPositionEpicRepository::with_pool_untracked(db.pool())
        .delete_by_id(doomed)
        .await
        .expect("cascade delete");

    assert_eq!(
        triggered_list(&db.pool(), first).await,
        [("A".to_owned(), 0), ("D".to_owned(), 1)]
    );
    assert_eq!(
        triggered_list(&db.pool(), second).await,
        [("Z".to_owned(), 0)]
    );

    let mut conn = db.pool().get().await.expect("checkout connection");
    let last: i64 = position_triggered_tasks::table
        .filter(position_triggered_tasks::board_id.eq(first))
        .filter(position_triggered_tasks::title.eq("D"))
        .select(position_triggered_tasks::id)
        .first(&mut conn)
        .await
        .expect("find D");
    PgPositionTriggeredTaskRepository::with_pool_untracked(db.pool())
        .move_up(last)
        .await
        .expect("move up");
    assert_eq!(
        triggered_list(&db.pool(), first).await,
        [("D".to_owned(), 0), ("A".to_owned(), 1)]
    );
}

/// `(title, rank)` of each triggered task in `board_id`, in list order.
async fn triggered_list(pool: &Pool, board_id: i64) -> Vec<(String, i64)> {
    let mut conn = pool.get().await.expect("checkout connection");
    position_triggered_tasks::table
        .filter(position_triggered_tasks::board_id.eq(board_id))
        .select((
            position_triggered_tasks::title,
            position_triggered_tasks::rank,
        ))
        .order(position_triggered_tasks::rank.asc())
        .load(&mut conn)
        .await
        .expect("load list")
}

/// Inserts `count` triggered tasks into `board_id`; the trigger assigns ranks.
async fn seed_triggered(pool: &Pool, board_id: i64, count: i64) {
    let mut conn = pool.get().await.expect("checkout connection");
    for i in 0..count {
        diesel::insert_into(position_triggered_tasks::table)
            .values((
                position_triggered_tasks::title.eq(format!("t-{i}")),
                position_triggered_tasks::board_id.eq(board_id),
            ))
            .execute(&mut conn)
            .await
            .expect("seed triggered task");
    }
}
