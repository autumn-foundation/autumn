//! Profile of a `dependent(..., on_delete = destroy)` cascade into a
//! soft-delete child.
//!
//! Workload: 4,000 actions on a forum through the generated repositories, on a
//! seeded fixture (`docs/perf/soft-delete-cascade/fixture.sql`) at three sizes.
//! 70% open a post with its newest 20 comments, 23% write a comment, 3% publish
//! a post, 2.5% remove one comment, 1.5% delete a post. Then one delete for
//! each of four comment counts shows what one call costs, with a soft-deleted
//! and with a hard-deleted post.
//!
//! It prints `pg_stat_statements`, table counters, and a hash of the end state
//! and of every page read. `docs/perf/soft-delete-cascade/README.md` holds the
//! results.
//!
//! It needs a Postgres 16 with `shared_preload_libraries = pg_stat_statements`,
//! and does nothing without its URL:
//!
//! ```text
//! SOFT_CASCADE_PROFILE_DATABASE_URL=postgres://… cargo test -p autumn-web \
//!   --features test-support --test integration_tests \
//!   soft_delete_cascade_profile -- --ignored --nocapture
//! ```

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::fmt::Write as _;
use std::time::Duration;

use autumn_web::config::DatabaseConfig;
use autumn_web::reexports::diesel::{self, QueryableByName, prelude::*, sql_types};
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use autumn_web::reexports::diesel_async::{
    AsyncConnection as _, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
};

const FIXTURE: &str = include_str!("../../../../docs/perf/soft-delete-cascade/fixture.sql");
const TIERS: [i64; 3] = [10_000, 40_000, 160_000];
const ACTIONS: u64 = 4_000;
/// The comment counts of posts 1 to 4, and again of posts 5 to 8.
const COUNTS: [i64; 4] = [10, 100, 1_000, 5_000];

mod schema {
    autumn_web::reexports::diesel::table! {
        sc_posts (id) {
            id -> Int8,
            title -> Text,
            body -> Text,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        sc_comments (id) {
            id -> Int8,
            post_id -> Int8,
            author -> Nullable<Text>,
            body -> Text,
            created_at -> Timestamp,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}

use schema::{sc_comments, sc_posts};

#[autumn_web::model(table = "sc_posts")]
pub struct ScPost {
    #[id]
    pub id: i64,
    pub title: String,
    pub body: String,
    #[default]
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(
    ScPost,
    table = "sc_posts",
    soft_delete,
    dependent(PgScCommentRepository, fk = "post_id", on_delete = destroy)
)]
pub trait ScPostRepository {}

#[autumn_web::model(table = "sc_comments")]
pub struct ScComment {
    #[id]
    pub id: i64,
    pub post_id: i64,
    pub author: Option<String>,
    pub body: String,
    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
    #[default]
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(ScComment, table = "sc_comments", soft_delete)]
pub trait ScCommentRepository {}

/// The same posts, deleted for good. The comments go with them.
mod hard {
    use super::PgScCommentRepository;
    use super::schema::sc_posts;

    #[autumn_web::model(table = "sc_posts")]
    pub struct ScHardPost {
        #[id]
        pub id: i64,
        pub title: String,
        pub body: String,
    }

    #[autumn_web::repository(
        ScHardPost,
        table = "sc_posts",
        dependent(PgScCommentRepository, fk = "post_id", on_delete = destroy)
    )]
    pub trait ScHardPostRepository {}
}

use hard::{PgScHardPostRepository, ScHardPostRepository as _};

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

/// The statements of the workload, without the harness's own.
const PROFILE_SQL: &str = "\
    WITH s AS ( \
        SELECT query AS q, SUM(calls) AS calls, SUM(rows) AS rows, \
               SUM(shared_blks_hit + shared_blks_read) AS buffers, SUM(shared_blks_read) AS disk, \
               SUM(temp_blks_written) AS temp, SUM(wal_records) AS recs, SUM(wal_bytes)::bigint AS wal \
        FROM pg_stat_statements \
        WHERE toplevel AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
          AND query !~* 'pg_stat_|pg_catalog|AS line|CHECKPOINT' \
        GROUP BY 1 \
    ), t AS (SELECT SUM(buffers) AS b, SUM(calls) AS c, SUM(wal) AS w, SUM(recs) AS r, \
                    SUM(temp) AS tmp FROM s) \
    SELECT line FROM ( \
        SELECT 0 AS o, 0::numeric AS k, format('TOTAL calls=%s buffers=%s temp=%s wal_records=%s wal_bytes=%s', \
               c, b, tmp, r, w) AS line FROM t \
        UNION ALL \
        SELECT 1, -buffers, format('buffers=%s (%s%%) calls=%s (%s%%) disk=%s rows=%s wal_records=%s wal_bytes=%s (%s%%) | %s', \
               buffers, round(100.0 * buffers / GREATEST(b, 1), 1), calls, round(100.0 * calls / c, 1), disk, \
               rows, recs, wal, round(100.0 * wal / GREATEST(w, 1), 1), left(q, 300)) \
        FROM s, t \
    ) x ORDER BY o, k, line";

const TABLES_SQL: &str = "\
    SELECT format('%s seq_scan=%s idx_scan=%s n_tup_ins=%s n_tup_upd=%s n_tup_hot_upd=%s n_tup_del=%s', \
                  relname, seq_scan, idx_scan, n_tup_ins, n_tup_upd, n_tup_hot_upd, n_tup_del) AS line \
    FROM pg_stat_user_tables WHERE relname LIKE 'sc\\_%' ORDER BY relname";

/// Every row, with the clock's own value left out: only whether the row is
/// deleted, and whether that was before this run.
const STATE_SQL: &str = "\
    SELECT format('posts=%s md5=%s comments=%s deleted=%s md5=%s', \
        (SELECT COUNT(*) FROM sc_posts), \
        (SELECT md5(string_agg(md5(id || title || body || (deleted_at IS NULL)), '' ORDER BY id)) FROM sc_posts), \
        COUNT(*), COUNT(deleted_at), \
        md5(string_agg(md5(id || ':' || post_id || COALESCE(author, '-') || body \
            || (deleted_at IS NULL) || COALESCE(deleted_at = '2026-11-15', false)), '' ORDER BY id))) AS line \
    FROM sc_comments";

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

    /// A post that the single calls do not use.
    fn post(&mut self, posts: i64) -> i64 {
        9 + i64::try_from(self.below(u64::try_from(posts - 8).expect("fits"))).expect("fits")
    }
}

async fn newest(pool: &Pool, post: i64) -> Vec<ScComment> {
    let mut conn = pool.get().await.expect("checkout");
    sc_comments::table
        .filter(sc_comments::post_id.eq(post))
        .filter(sc_comments::deleted_at.is_null())
        .order((sc_comments::created_at.desc(), sc_comments::id.desc()))
        .limit(20)
        .select(ScComment::as_select())
        .load(&mut conn)
        .await
        .expect("newest")
}

async fn run_actions(
    posts_repo: &PgScPostRepository,
    comments_repo: &PgScCommentRepository,
    pool: &Pool,
    posts: i64,
) -> String {
    let mut rng = Rng(42);
    let mut pages = String::new();
    for n in 0..ACTIONS {
        let action = rng.below(1_000);
        let id = rng.post(posts);
        let live = posts_repo.find_by_id(id).await.expect("find").is_some();
        write!(pages, "{action}:{id}:{live}:").expect("string");
        match action {
            0..=699 => {
                let ids: Vec<i64> = newest(pool, id).await.iter().map(|c| c.id).collect();
                write!(pages, "{ids:?};").expect("string");
            }
            700..=929 => {
                let new = NewScComment {
                    post_id: id,
                    author: Some(format!("user_{}", n % 97)),
                    body: "A new comment. ".repeat(4 + usize::try_from(n % 20).expect("fits")),
                };
                comments_repo.save(&new).await.expect("comment");
            }
            930..=959 => {
                let new = NewScPost {
                    title: format!("Published in action {n}"),
                    body: "A new post. ".repeat(20 + usize::try_from(n % 90).expect("fits")),
                };
                posts_repo.save(&new).await.expect("publish");
            }
            960..=984 => {
                if let Some(comment) = newest(pool, id).await.first() {
                    comments_repo
                        .delete_by_id(comment.id)
                        .await
                        .expect("remove");
                }
            }
            _ if live => posts_repo.delete_by_id(id).await.expect("delete"),
            _ => {}
        }
    }
    pages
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

async fn fixture(conn: &mut AsyncPgConnection, posts: i64) {
    // `VACUUM` cannot run in the implicit transaction of a multi-statement
    // string, so send the fixture one statement at a time.
    for statement in split_statements(&FIXTURE.replace("{POSTS}", &posts.to_string())) {
        conn.batch_execute(&statement)
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
}

async fn reset(conn: &mut AsyncPgConnection) {
    lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
    lines(conn, "SELECT pg_stat_reset()::text AS line").await;
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or SOFT_CASCADE_PROFILE_DATABASE_URL"]
async fn soft_delete_cascade_profile() {
    let Ok(url) = std::env::var("SOFT_CASCADE_PROFILE_DATABASE_URL") else {
        println!("SOFT_CASCADE_PROFILE_DATABASE_URL is not set: nothing to profile");
        return;
    };
    let mut conn = AsyncPgConnection::establish(&url)
        .await
        .expect("side connection");
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .expect("extension");

    for posts in TIERS {
        fixture(&mut conn, posts).await;
        // A new pool for each size: the last one's plans are for other tables.
        let pool: Pool = autumn_web::db::create_pool(&DatabaseConfig {
            url: Some(url.clone()),
            pool_size: 4,
            ..Default::default()
        })
        .expect("pool")
        .expect("a database URL is set");
        let posts_repo = PgScPostRepository::with_pool_untracked(pool.clone());
        let comments_repo = PgScCommentRepository::with_pool_untracked(pool.clone());
        let hard_repo = PgScHardPostRepository::with_pool_untracked(pool.clone());
        conn.batch_execute("CHECKPOINT").await.expect("checkpoint");
        reset(&mut conn).await;
        let pages = run_actions(&posts_repo, &comments_repo, &pool, posts).await;
        println!("\n=== {ACTIONS} actions, POSTS={posts} ===");
        for line in lines(&mut conn, PROFILE_SQL).await {
            println!("{line}");
        }
        // An idle backend sends its last table counters after 10 s.
        tokio::time::sleep(Duration::from_secs(11)).await;
        for sql in [TABLES_SQL, STATE_SQL] {
            for line in lines(&mut conn, sql).await {
                println!("{line}");
            }
        }
        let hash = lines(&mut conn, &format!("SELECT md5($x${pages}$x$) AS line")).await;
        println!("pages bytes={} md5={}", pages.len(), hash[0]);

        println!("--- one delete ---");
        for (post, count) in (1..).zip(COUNTS) {
            for kind in ["soft", "hard"] {
                // No first touch of a page after a checkpoint is in the numbers.
                conn.batch_execute("UPDATE sc_comments SET author = author WHERE post_id <= 8")
                    .await
                    .expect("warm");
                reset(&mut conn).await;
                if kind == "soft" {
                    posts_repo.delete_by_id(post).await.expect("soft");
                } else {
                    hard_repo.delete_by_id(post + 4).await.expect("hard");
                }
                let profile = lines(&mut conn, PROFILE_SQL).await;
                println!("comments={count} {kind}: {}", profile[0]);
                if count == 1_000 {
                    for line in &profile[1..] {
                        println!("    {line}");
                    }
                }
            }
        }
        println!("{}", lines(&mut conn, STATE_SQL).await[0]);
    }
}
