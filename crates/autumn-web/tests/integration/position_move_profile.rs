//! Profile of the `position(...)` move methods on a kanban workload.
//!
//! Workload: 1,000 user actions through the generated repository, on a seeded
//! fixture (`docs/perf/position-move/fixture.sql`) at three sizes. Each action
//! is followed by the page read that re-renders the board. 65% of the actions
//! are moves, the rest are card edits, inserts and deletes. Then one `move_down`
//! and one drag for each of four board sizes show how one move scales.
//!
//! It prints `pg_stat_statements`, table and WAL counters, and a hash of the
//! end state (each card's board and rank). `docs/perf/position-move/README.md`
//! holds the results.
//!
//! It needs a Postgres 16 with `shared_preload_libraries = pg_stat_statements`,
//! and does nothing without its URL:
//!
//! ```text
//! POSITION_PROFILE_DATABASE_URL=postgres://… cargo test -p autumn-web \
//!   --features test-support --test integration_tests position_move_profile \
//!   -- --ignored --nocapture
//! ```

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::fmt::Write as _;

use autumn_web::Patch;
use autumn_web::reexports::diesel::{self, QueryableByName, prelude::*, sql_types};
use autumn_web::reexports::diesel_async::pooled_connection::AsyncDieselConnectionManager;
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use autumn_web::reexports::diesel_async::{AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};

const FIXTURE: &str = include_str!("../../../../docs/perf/position-move/fixture.sql");
const TIERS: [i64; 3] = [50_000, 200_000, 800_000];
const ACTIONS: u64 = 1_000;

mod schema {
    autumn_web::reexports::diesel::table! {
        pm_cards (id) {
            id -> Int8,
            title -> Text,
            description -> Nullable<Text>,
            board_id -> Int8,
            rank -> Int8,
        }
    }
}

use schema::pm_cards;

#[autumn_web::model(table = "pm_cards")]
pub struct PmCard {
    #[id]
    pub id: i64,
    pub title: String,
    pub description: Option<String>,
    pub board_id: i64,
    #[position]
    pub rank: i64,
}

#[autumn_web::repository(
    PmCard,
    table = "pm_cards",
    position(column = "rank", scope = "board_id")
)]
pub trait PmCardRepository {}

type Pool = DeadPool<autumn_web::RuntimeConnection>;

#[derive(QueryableByName)]
struct Line {
    #[diesel(sql_type = sql_types::Text)]
    line: String,
}

/// One text line for each row of `sql`, which must select a `line` column.
async fn lines(conn: &mut AsyncPgConnection, sql: &str) -> Vec<String> {
    let rows: Vec<Line> = diesel::sql_query(sql)
        .load(conn)
        .await
        .unwrap_or_else(|e| panic!("{e}: {sql}"));
    rows.into_iter().map(|row| row.line).collect()
}

const PROFILE_SQL: &str = "\
    WITH s AS ( \
        SELECT regexp_replace(query, '\\s+', ' ', 'g') AS q, calls, rows, \
               shared_blks_hit + shared_blks_read AS buffers, shared_blks_read AS disk, \
               shared_blks_dirtied AS dirtied, temp_blks_written AS temp, \
               wal_records AS recs, wal_bytes::bigint AS wal \
        FROM pg_stat_statements \
        WHERE toplevel AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
          AND query !~* 'pg_stat_|pg_catalog' \
    ), t AS (SELECT SUM(buffers) AS b, SUM(calls) AS c, SUM(wal) AS w, SUM(recs) AS r, \
                    SUM(dirtied) AS d, SUM(temp) AS tmp FROM s) \
    SELECT line FROM ( \
        SELECT 0 AS o, 0::numeric AS k, format('TOTAL calls=%s buffers=%s dirtied=%s temp=%s wal_records=%s wal_bytes=%s', \
               c, b, d, tmp, r, w) AS line FROM t \
        UNION ALL \
        SELECT 1, -buffers, format('buffers=%s (%s%%) disk=%s calls=%s (%s%%) rows=%s wal_records=%s wal_bytes=%s (%s%%) | %s', \
               buffers, round(100.0 * buffers / b, 1), disk, calls, round(100.0 * calls / c, 1), \
               rows, recs, wal, round(100.0 * wal / GREATEST(w, 1), 1), left(q, 420)) \
        FROM s, t \
    ) x ORDER BY o, k, line";

const TABLES_SQL: &str = "\
    SELECT format('%s seq_scan=%s seq_tup_read=%s idx_scan=%s idx_tup_fetch=%s n_tup_upd=%s n_tup_hot_upd=%s', \
                  relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch, n_tup_upd, n_tup_hot_upd) AS line \
    FROM pg_stat_user_tables WHERE relname = 'pm_cards' \
    UNION ALL \
    SELECT format('%s idx_scan=%s idx_tup_read=%s', indexrelname, idx_scan, idx_tup_read) \
    FROM pg_stat_user_indexes WHERE relname = 'pm_cards'";

const STATE_SQL: &str = "\
    SELECT format('cards=%s end state md5=%s boards with a gap or a duplicate=%s', \
        (SELECT COUNT(*) FROM pm_cards), \
        (SELECT md5(string_agg(id || ':' || board_id || ':' || rank || ':' || title, ',' ORDER BY id)) FROM pm_cards), \
        (SELECT COUNT(*) FROM (SELECT 1 FROM pm_cards GROUP BY board_id \
            HAVING MIN(rank) <> 0 OR MAX(rank) <> COUNT(*) - 1 OR COUNT(DISTINCT rank) <> COUNT(*)) x)) AS line";

/// Deterministic stream (splitmix64), so both arms run the same actions.
struct Rng(u64);

impl Rng {
    const fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }
}

/// The page read after an action: the first page of the board, in list order.
async fn board_page(pool: &Pool, board_id: i64) -> Vec<PmCard> {
    let mut conn = pool.get().await.expect("checkout");
    pm_cards::table
        .filter(pm_cards::board_id.eq(board_id))
        .order(pm_cards::rank.asc())
        .limit(50)
        .select(PmCard::as_select())
        .load(&mut conn)
        .await
        .expect("page")
}

/// `count` boards, each drawn in proportion to the square root of its size: a
/// large board is used more than a small one, but not 100 times more.
async fn draw_boards(conn: &mut AsyncPgConnection, count: u64) -> Vec<i64> {
    lines(
        conn,
        &format!(
            "WITH w AS (SELECT board_id, SUM(sqrt(COUNT(*))) OVER (ORDER BY board_id) AS hi, \
                        SUM(sqrt(COUNT(*))) OVER () AS total FROM pm_cards GROUP BY board_id), \
                  d AS (SELECT n, (hashint8extended(n, 7) & 1073741823) / 1073741824.0 AS u \
                        FROM generate_series(1, {count}) AS n) \
             SELECT (SELECT board_id FROM w WHERE hi > d.u * total ORDER BY hi LIMIT 1)::text AS line \
             FROM d ORDER BY n"
        ),
    )
    .await
    .iter()
    .map(|line| line.parse().expect("board id"))
    .collect()
}

async fn reset(conn: &mut AsyncPgConnection) {
    conn.batch_execute("CHECKPOINT").await.expect("checkpoint");
    lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
    lines(conn, "SELECT pg_stat_reset()::text AS line").await;
}

async fn run_actions(repo: &PgPmCardRepository, pool: &Pool, boards: &[i64]) {
    let mut rng = Rng(42);
    for (n, &board_id) in boards.iter().enumerate() {
        let page = board_page(pool, board_id).await;
        let pick = |rng: &mut Rng| {
            let len = u64::try_from(page.len()).expect("fits");
            page[usize::try_from(rng.below(len)).expect("fits")].id
        };
        let id = pick(&mut rng);
        match rng.below(100) {
            0..=14 => repo.move_up(id).await.expect("move_up"),
            15..=29 => repo.move_down(id).await.expect("move_down"),
            30..=42 => repo.move_before(id, pick(&mut rng)).await.expect("before"),
            43..=54 => repo.move_after(id, pick(&mut rng)).await.expect("after"),
            55..=59 => repo.move_to(id, 0).await.expect("to top"),
            60..=64 => repo.move_to(id, i64::MAX).await.expect("to bottom"),
            65..=84 => {
                let changes = UpdatePmCard {
                    title: Patch::Set(format!("Edited in action {n}")),
                    ..Default::default()
                };
                repo.update(id, &changes).await.expect("edit");
            }
            85..=94 => {
                let card = NewPmCard {
                    title: format!("New in action {n}"),
                    description: None,
                    board_id,
                };
                repo.save(&card).await.expect("insert");
            }
            _ => repo.delete_by_id(id).await.expect("delete"),
        }
        board_page(pool, board_id).await;
    }
}

/// One `move_down` from the top and one drag of 10 places, on a board of each
/// size. Boards 9,000,001 and up: outside the fixture's range.
async fn scaling(repo: &PgPmCardRepository, pool: &Pool, conn: &mut AsyncPgConnection) {
    for (n, size) in [20_i64, 200, 2_000, 20_000].into_iter().enumerate() {
        let board = 9_000_001 + i64::try_from(n).expect("fits");
        conn.batch_execute(&format!(
            "INSERT INTO pm_boards (id, name) VALUES ({board}, 'scaling'); \
             ALTER TABLE pm_cards DISABLE TRIGGER USER; \
             INSERT INTO pm_cards (title, description, board_id, rank) \
             SELECT 'Card ' || g, repeat(md5(g::text), 6), {board}, g FROM generate_series(0, {size} - 1) g; \
             ALTER TABLE pm_cards ENABLE TRIGGER USER;"
        ))
        .await
        .expect("scaling board");
        conn.batch_execute("VACUUM (ANALYZE) pm_cards")
            .await
            .expect("vacuum");
        let first = board_page(pool, board).await[0].id;
        for (label, places) in [("move_down", 1), ("drag 10 places", 10)] {
            // The first move after a checkpoint writes full pages. Move once
            // before the reset, so the figure is the steady state.
            repo.move_to(first, places).await.expect("warm");
            repo.move_to(first, 0).await.expect("warm");
            lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
            if places == 1 {
                repo.move_down(first).await.expect("move_down");
            } else {
                repo.move_to(first, places).await.expect("drag");
            }
            let total = lines(conn, PROFILE_SQL).await.remove(0);
            println!("scaling board={size} {label}: {total}");
            repo.move_to(first, 0).await.expect("back");
        }
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or POSITION_PROFILE_DATABASE_URL"]
async fn position_move_profile() {
    let Ok(url) = std::env::var("POSITION_PROFILE_DATABASE_URL") else {
        println!("POSITION_PROFILE_DATABASE_URL is not set: nothing to profile");
        return;
    };
    let pool: Pool = DeadPool::builder(AsyncDieselConnectionManager::new(&url))
        .max_size(1)
        .build()
        .expect("pool");
    let repo = PgPmCardRepository::with_pool_untracked(pool.clone());
    let mut conn =
        <AsyncPgConnection as autumn_web::reexports::diesel_async::AsyncConnection>::establish(
            &url,
        )
        .await
        .expect("side connection");
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .expect("extension");

    for cards in TIERS {
        // `VACUUM` and `CHECKPOINT` cannot run in the implicit transaction of
        // a multi-statement string, so send the fixture one statement at a time.
        for statement in split_statements(&FIXTURE.replace("{CARDS}", &cards.to_string())) {
            conn.batch_execute(&statement)
                .await
                .unwrap_or_else(|e| panic!("{e}: {statement}"));
        }
        let boards = draw_boards(&mut conn, ACTIONS).await;
        reset(&mut conn).await;
        run_actions(&repo, &pool, &boards).await;
        tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
        println!("\n=== {ACTIONS} actions, fixture CARDS={cards} ===");
        for line in lines(&mut conn, PROFILE_SQL).await {
            println!("{line}");
        }
        for line in lines(&mut conn, TABLES_SQL).await {
            println!("{line}");
        }
        for line in lines(&mut conn, STATE_SQL).await {
            println!("{line}");
        }
        if cards == TIERS[0] {
            scaling(&repo, &pool, &mut conn).await;
        }
    }
}

/// Random lists and moves, for a build before and a build after a change to
/// the move methods: both must print the same hash. A third of the lists are
/// contiguous, a third have gaps and a third have duplicates. Moves name rows
/// that are missing or in another list too, and every error text is hashed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers) or POSITION_PROFILE_DATABASE_URL"]
async fn position_move_equivalence() {
    let Ok(url) = std::env::var("POSITION_PROFILE_DATABASE_URL") else {
        println!("POSITION_PROFILE_DATABASE_URL is not set: nothing to compare");
        return;
    };
    let pool: Pool = DeadPool::builder(AsyncDieselConnectionManager::new(&url))
        .max_size(1)
        .build()
        .expect("pool");
    let repo = PgPmCardRepository::with_pool_untracked(pool.clone());
    for statement in split_statements(&FIXTURE.replace("{CARDS}", "400")) {
        let mut conn = pool.get().await.expect("checkout");
        conn.batch_execute(&statement).await.expect("fixture");
    }
    let mut rng = Rng(7);
    let mut log = String::new();
    let (mut moves, mut errors) = (0, 0);
    for list in 0..600_u64 {
        let board = 1_000 + i64::try_from(list).expect("fits");
        let len = rng.below(12);
        let mut conn = pool.get().await.expect("checkout");
        conn.batch_execute(&format!(
            "INSERT INTO pm_boards (id, name) VALUES ({board}, 'list')"
        ))
        .await
        .expect("board");
        for n in 0..len {
            let rank = match list % 3 {
                0 => n,
                1 => n * 2 + rng.below(2),
                _ => rng.below(len),
            };
            conn.batch_execute(&format!(
                "INSERT INTO pm_cards (id, title, board_id) VALUES ({board} * 100 + {n}, 'c', {board}); \
                 UPDATE pm_cards SET rank = {rank} WHERE id = {board} * 100 + {n}"
            ))
            .await
            .expect("card");
        }
        drop(conn);
        for _ in 0..12 {
            // One past the end is a missing row; -100 is the list before.
            let id = board * 100 + i64::try_from(rng.below(len + 1)).expect("fits");
            let mut other = board * 100 + i64::try_from(rng.below(len + 1)).expect("fits");
            if rng.below(10) == 0 {
                other -= 100;
            }
            let target = i64::try_from(rng.below(len + 6)).expect("fits") - 3;
            let result = match rng.below(5) {
                0 => repo.move_to(id, target).await,
                1 => repo.move_up(id).await,
                2 => repo.move_down(id).await,
                3 => repo.move_before(id, other).await,
                _ => repo.move_after(id, other).await,
            };
            moves += 1;
            if let Err(error) = result {
                errors += 1;
                log.push_str(&error.to_string());
            }
            let mut conn = pool.get().await.expect("checkout");
            let rows: Vec<(i64, i64)> = pm_cards::table
                .filter(pm_cards::board_id.eq_any([board - 1, board]))
                .select((pm_cards::id, pm_cards::rank))
                .order(pm_cards::id.asc())
                .load(&mut conn)
                .await
                .expect("state");
            writeln!(log, "{rows:?}").expect("write to a String");
        }
    }
    let mut conn = pool.get().await.expect("checkout");
    let hash = lines(&mut conn, &format!("SELECT md5($x${log}$x$) AS line")).await;
    println!(
        "moves={moves} errors={errors} md5 of every state and error={}",
        hash[0]
    );
}

/// Split at each `;` that ends a line, outside a `$$` body.
fn split_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut in_body = false;
    for line in sql.lines().filter(|line| !line.starts_with("--")) {
        in_body ^= line.matches("$$").count() % 2 == 1;
        current.push_str(line);
        current.push('\n');
        if !in_body && line.trim_end().ends_with(';') {
            statements.push(std::mem::take(&mut current));
        }
    }
    statements
}
