//! Profile of `delete_many` on a repository with commit hooks.
//!
//! Workload: 600 actions on a comment table through the generated repository,
//! on a seeded fixture (`docs/perf/bulk-delete-commit-hooks/fixture.sql`) at
//! three sizes. 45% post a comment, 30% edit one, and 25% clear a batch of the
//! moderation queue with `delete_many`. Every queued hook runs after
//! each action, as an app's hook worker does. Then one `delete_many` for each of five batch
//! sizes shows how one call scales, without the dispatcher's statements.
//!
//! It prints `pg_stat_statements`, table and WAL counters, and a hash of the
//! end state and of every hook that ran.
//! `docs/perf/bulk-delete-commit-hooks/README.md` holds the results.
//!
//! It needs a Postgres 16 with `shared_preload_libraries = pg_stat_statements`,
//! and does nothing without its URL:
//!
//! ```text
//! BULK_DELETE_PROFILE_DATABASE_URL=postgres://… cargo test -p autumn-web \
//!   --features test-support --test integration_tests bulk_delete_commit_hooks_profile \
//!   -- --ignored --nocapture
//! ```

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::sync::Mutex;
use std::time::Duration;

use autumn_web::config::DatabaseConfig;
use autumn_web::hooks::{MutationContext, MutationHooks};
use autumn_web::reexports::diesel::{self, QueryableByName, prelude::*, sql_types};
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use autumn_web::reexports::diesel_async::{
    AsyncConnection as _, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
};
use autumn_web::{AutumnResult, Patch};

const FIXTURE: &str = include_str!("../../../../docs/perf/bulk-delete-commit-hooks/fixture.sql");
const HOOK_QUEUE: [&str; 2] = [
    include_str!(
        "../../repository_commit_hook_migrations/20260515000000_create_repository_commit_hook_queue/up.sql"
    ),
    include_str!(
        "../../repository_commit_hook_migrations/20261019120000_commit_hook_sweep_index/up.sql"
    ),
];
const TIERS: [i64; 3] = [400_000, 1_000_000, 3_000_000];
const ACTIONS: u64 = 600;
const BATCHES: [i64; 5] = [1, 10, 100, 1_000, 5_000];

mod schema {
    autumn_web::reexports::diesel::table! {
        bh_comments (id) {
            id -> Int8,
            post_id -> Int8,
            author -> Text,
            author_email -> Nullable<Text>,
            body -> Text,
            flagged -> Bool,
        }
    }
}

use schema::bh_comments;

#[autumn_web::model(table = "bh_comments")]
pub struct BhComment {
    #[id]
    pub id: i64,
    pub post_id: i64,
    pub author: String,
    pub author_email: Option<String>,
    pub body: String,
    pub flagged: bool,
}

/// `<event>:<id>:<record>` of every commit hook that ran.
static RAN: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn ran(event: &str, record: &BhComment) {
    RAN.lock()
        .expect("log")
        .push(format!("{event}:{}:{record:?}", record.id));
}

#[derive(Clone, Default)]
pub struct BhCommentHooks;

impl MutationHooks for BhCommentHooks {
    type Model = BhComment;
    type NewModel = NewBhComment;
    type UpdateModel = UpdateBhComment;

    async fn after_create_commit(
        &self,
        _ctx: &mut MutationContext,
        record: &BhComment,
    ) -> AutumnResult<()> {
        ran("create", record);
        Ok(())
    }

    async fn after_update_commit(
        &self,
        _ctx: &mut MutationContext,
        record: &BhComment,
    ) -> AutumnResult<()> {
        ran("update", record);
        Ok(())
    }

    async fn after_delete_commit(
        &self,
        _ctx: &mut MutationContext,
        record: &BhComment,
    ) -> AutumnResult<()> {
        ran("delete", record);
        Ok(())
    }
}

#[autumn_web::repository(
    BhComment,
    table = "bh_comments",
    hooks = BhCommentHooks,
    commit_hooks = true
)]
pub trait BhCommentRepository {}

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

/// The statements of the workload. `{KEEP}` filters them.
const PROFILE_SQL: &str = "\
    WITH s AS ( \
        SELECT regexp_replace(query, '\\s+', ' ', 'g') AS q, calls, rows, \
               shared_blks_hit + shared_blks_read AS buffers, shared_blks_read AS disk, \
               temp_blks_written AS temp, wal_records AS recs, wal_bytes::bigint AS wal \
        FROM pg_stat_statements \
        WHERE toplevel AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
          AND query !~* 'pg_stat_|pg_catalog|AS line|AS ready' AND {KEEP} \
    ), t AS (SELECT SUM(buffers) AS b, SUM(calls) AS c, SUM(wal) AS w, SUM(recs) AS r, \
                    SUM(temp) AS tmp FROM s) \
    SELECT line FROM ( \
        SELECT 0 AS o, 0::numeric AS k, format('TOTAL calls=%s buffers=%s temp=%s wal_records=%s wal_bytes=%s', \
               c, b, tmp, r, w) AS line FROM t \
        UNION ALL \
        SELECT 1, -calls, format('calls=%s (%s%%) buffers=%s (%s%%) disk=%s rows=%s wal_records=%s wal_bytes=%s (%s%%) | %s', \
               calls, round(100.0 * calls / c, 1), buffers, round(100.0 * buffers / GREATEST(b, 1), 1), disk, \
               rows, recs, wal, round(100.0 * wal / GREATEST(w, 1), 1), left(q, 330)) \
        FROM s, t \
    ) x ORDER BY o, k, line";

/// Everything but the dispatcher's claim, ack and stale-row recovery.
const REQUEST_ONLY: &str =
    "query !~ 'SKIP LOCKED|status = .completed.|interval|WHERE id = \\$1 AND claimed_by'";

const TABLES_SQL: &str = "\
    SELECT format('%s seq_scan=%s idx_scan=%s n_tup_ins=%s n_tup_upd=%s n_tup_hot_upd=%s n_tup_del=%s', \
                  relname, seq_scan, idx_scan, n_tup_ins, n_tup_upd, n_tup_hot_upd, n_tup_del) AS line \
    FROM pg_stat_user_tables WHERE relname IN ('bh_comments', 'autumn_repository_commit_hooks') \
    ORDER BY relname";

/// The rows left, and the queue without its random ids and its times.
const STATE_SQL: &str = "\
    SELECT format('comments=%s md5=%s hooks=%s', \
        (SELECT COUNT(*) FROM bh_comments), \
        (SELECT md5(string_agg(md5(c::text), '' ORDER BY id)) FROM bh_comments c), \
        (SELECT string_agg(hook_name || '/' || status || '/' || attempt || '=' || n, ' ' ORDER BY hook_name, status, attempt) \
         FROM (SELECT hook_name, status, attempt, COUNT(*) AS n FROM autumn_repository_commit_hooks \
               WHERE handler_key <> 'history' GROUP BY 1, 2, 3) h)) AS line";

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

/// The oldest `count` comments of the moderation queue.
async fn moderation_queue(pool: &Pool, count: i64) -> Vec<i64> {
    let mut conn = pool.get().await.expect("checkout");
    bh_comments::table
        .filter(bh_comments::flagged)
        .order(bh_comments::id.asc())
        .limit(count)
        .select(bh_comments::id)
        .load(&mut conn)
        .await
        .expect("queue page")
}

async fn reset(conn: &mut AsyncPgConnection) {
    conn.batch_execute("CHECKPOINT").await.expect("checkpoint");
    lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
    lines(conn, "SELECT pg_stat_reset()::text AS line").await;
    RAN.lock().expect("log").clear();
}

/// Run every queued hook, as the app's hook worker does, and wait for the ones
/// that the dispatcher of this process claimed first.
async fn run_hooks(pool: &Pool) {
    autumn_web::test::drain_ready_repository_commit_hooks(pool, usize::MAX).await;
    let mut conn = pool.get().await.expect("checkout");
    while lines(
        &mut conn,
        "SELECT status AS line FROM autumn_repository_commit_hooks \
         WHERE status = 'running' LIMIT 1",
    )
    .await
    .first()
    .is_some()
    {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

async fn run_actions(repo: &PgBhCommentRepository, pool: &Pool, comments: u64) {
    let mut rng = Rng(42);
    for n in 0..ACTIONS {
        match rng.below(100) {
            0..=44 => {
                let comment = NewBhComment {
                    post_id: i64::try_from(1 + rng.below(1_000)).expect("fits"),
                    author: format!("user{n}"),
                    author_email: (n % 5 < 3).then(|| format!("user{n}@example.com")),
                    body: format!("Comment of action {n}"),
                    flagged: false,
                };
                repo.save(&comment).await.expect("post");
            }
            45..=74 => {
                let changes = UpdateBhComment {
                    body: Patch::Set(format!("Edited in action {n}")),
                    ..Default::default()
                };
                let id = i64::try_from(1 + rng.below(comments)).expect("fits");
                // A row that an earlier bulk delete removed is a 404.
                let _ = repo.update(id, &changes).await;
            }
            _ => {
                let size = match rng.below(100) {
                    0..=74 => 5 + rng.below(46),
                    75..=94 => 51 + rng.below(200),
                    _ => 1_000 + rng.below(1_001),
                };
                let ids = moderation_queue(pool, i64::try_from(size).expect("fits")).await;
                repo.delete_many(&ids).await.expect("bulk delete");
            }
        }
        run_hooks(pool).await;
    }
}

/// Split at each `;` that ends a line.
fn split_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    for line in sql.lines().filter(|line| !line.starts_with("--")) {
        current.push_str(line);
        current.push('\n');
        if line.trim_end().ends_with(';') {
            statements.push(std::mem::take(&mut current));
        }
    }
    statements
}

async fn fixture(conn: &mut AsyncPgConnection, comments: i64) {
    // `VACUUM` cannot run in the implicit transaction of a multi-statement
    // string, so send the fixture one statement at a time.
    for statement in split_statements(&FIXTURE.replace("{COMMENTS}", &comments.to_string())) {
        conn.batch_execute(&statement)
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
    for up in HOOK_QUEUE {
        conn.batch_execute(up).await.expect("hook queue migration");
    }
    // A week of finished hooks: the retention sweep keeps them that long.
    conn.batch_execute(&format!(
        "INSERT INTO autumn_repository_commit_hooks \
             (id, handler_key, hook_name, status, enqueued_at, started_at, finished_at, run_at) \
         SELECT gen_random_uuid()::text, 'history', \
                CASE WHEN g % 10 < 6 THEN 'create' WHEN g % 10 < 9 THEN 'update' ELSE 'delete' END, \
                'completed', t, t, t, t \
         FROM (SELECT g, NOW() - g * INTERVAL '7 days' / {rows} AS t \
               FROM generate_series({rows}, 1, -1) AS g) s",
        rows = comments / 5
    ))
    .await
    .expect("hook history");
    conn.batch_execute("VACUUM (ANALYZE) autumn_repository_commit_hooks")
        .await
        .expect("vacuum");
}

/// Hash of every hook that ran since the last reset, in id order.
async fn hooks_hash(conn: &mut AsyncPgConnection) -> String {
    let mut log = std::mem::take(&mut *RAN.lock().expect("log"));
    log.sort();
    let hash = lines(
        conn,
        &format!("SELECT md5($x${}$x$) AS line", log.join("\n")),
    )
    .await
    .remove(0);
    format!("hooks run={} md5={hash}", log.len())
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or BULK_DELETE_PROFILE_DATABASE_URL"]
async fn bulk_delete_commit_hooks_profile() {
    let Ok(url) = std::env::var("BULK_DELETE_PROFILE_DATABASE_URL") else {
        println!("BULK_DELETE_PROFILE_DATABASE_URL is not set: nothing to profile");
        return;
    };
    // The pool a production app uses, with its own way to check a connection.
    let pool: Pool = autumn_web::db::create_pool(&DatabaseConfig {
        url: Some(url.clone()),
        pool_size: 4,
        ..Default::default()
    })
    .expect("pool")
    .expect("a database URL is set");
    let repo = PgBhCommentRepository::with_pool_untracked(pool.clone());
    let mut conn = AsyncPgConnection::establish(&url)
        .await
        .expect("side connection");
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .expect("extension");

    for comments in TIERS {
        fixture(&mut conn, comments).await;
        reset(&mut conn).await;
        run_actions(&repo, &pool, u64::try_from(comments).expect("fits")).await;
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        println!("\n=== {ACTIONS} actions, COMMENTS={comments} ===");
        for sql in [PROFILE_SQL, TABLES_SQL, STATE_SQL] {
            for line in lines(&mut conn, &sql.replace("{KEEP}", "TRUE")).await {
                println!("{line}");
            }
        }
        println!("{}", hooks_hash(&mut conn).await);

        println!("--- one delete_many, without the dispatcher's statements ---");
        for batch in BATCHES {
            let ids = moderation_queue(&pool, batch).await;
            // The first run after a checkpoint writes full pages.
            conn.batch_execute(
                "UPDATE bh_comments SET flagged = flagged WHERE flagged AND id <= \
                 (SELECT MAX(id) FROM (SELECT id FROM bh_comments WHERE flagged ORDER BY id LIMIT 5000) q)",
            )
            .await
            .expect("warm");
            lines(&mut conn, "SELECT pg_stat_statements_reset()::text AS line").await;
            repo.delete_many(&ids).await.expect("bulk delete");
            run_hooks(&pool).await;
            let profile = lines(&mut conn, &PROFILE_SQL.replace("{KEEP}", REQUEST_ONLY)).await;
            println!("batch={batch} {}", profile[0]);
            for line in &profile[1..] {
                if batch == 1_000 {
                    println!("    {line}");
                }
            }
        }
        println!("{}", hooks_hash(&mut conn).await);
    }
}
