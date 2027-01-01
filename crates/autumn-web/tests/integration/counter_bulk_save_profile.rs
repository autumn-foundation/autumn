//! Profile of a bulk save of counter-cached rows.
//!
//! Workload: 2,000 actions on a forum through the generated repositories, on
//! the seeded fixture of `docs/perf/counter-bulk-delete` at three sizes. A post
//! and a user each count their comments. 75.5% open a post with its newest 20
//! comments, 22% write a comment, 1.5% import a file of 10 to 1,000 comments
//! with `save_many`, 1% move 10 to 100 comments to another post with
//! `update_many`. Then one `save_many` for each of four batch sizes shows what
//! one call costs, with and without `counter_cache_tenant`.
//!
//! It prints `pg_stat_statements`, table counters, and a hash of the end state
//! and of every page read. `docs/perf/counter-bulk-save/README.md` holds the
//! results.
//!
//! It needs a Postgres 16 with `shared_preload_libraries = pg_stat_statements`,
//! and does nothing without its URL:
//!
//! ```text
//! COUNTER_SAVE_PROFILE_DATABASE_URL=postgres://… cargo test -p autumn-web \
//!   --features test-support --test integration_tests \
//!   counter_bulk_save_profile -- --ignored --nocapture
//! ```

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::fmt::Write as _;
use std::time::Duration;

use autumn_web::config::DatabaseConfig;
use autumn_web::hooks::Patch;
use autumn_web::reexports::diesel::{self, QueryableByName, prelude::*, sql_types};
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use autumn_web::reexports::diesel_async::{
    AsyncConnection as _, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
};

const FIXTURE: &str = include_str!("../../../../docs/perf/counter-bulk-delete/fixture.sql");
const TIERS: [i64; 3] = [4_000, 16_000, 64_000];
const ACTIONS: u64 = 2_000;
const BATCHES: [usize; 4] = [1, 10, 100, 1_000];

mod schema {
    autumn_web::reexports::diesel::table! {
        cb_users (id) {
            id -> Int8,
            tenant_id -> Text,
            name -> Text,
            comment_count -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        cb_posts (id) {
            id -> Int8,
            tenant_id -> Text,
            title -> Text,
            body -> Text,
            comment_count -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        cb_comments (id) {
            id -> Int8,
            tenant_id -> Text,
            post_id -> Int8,
            author_id -> Int8,
            body -> Text,
            created_at -> Timestamp,
        }
    }
}

use schema::{cb_comments, cb_posts, cb_users};

#[autumn_web::model(table = "cb_users")]
pub struct CbUser {
    #[id]
    pub id: i64,
    pub tenant_id: autumn_web::tenancy::TenantId,
    pub name: String,
    #[default]
    pub comment_count: i64,
}

#[autumn_web::model(table = "cb_posts")]
pub struct CbPost {
    #[id]
    pub id: i64,
    pub tenant_id: autumn_web::tenancy::TenantId,
    pub title: String,
    pub body: String,
    #[default]
    pub comment_count: i64,
}

#[autumn_web::repository(CbPost, table = "cb_posts")]
pub trait CbPostRepository {}

#[autumn_web::model(table = "cb_comments")]
#[belongs_to(CbPost, fk = post_id, counter_cache = "comment_count")]
#[belongs_to(CbUser, fk = author_id, name = author, counter_cache = "comment_count")]
pub struct CbComment {
    #[id]
    pub id: i64,
    pub tenant_id: autumn_web::tenancy::TenantId,
    pub post_id: i64,
    pub author_id: i64,
    pub body: String,
    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
}

#[autumn_web::repository(CbComment, table = "cb_comments")]
pub trait CbCommentRepository {}

/// The same comments, with each counter confined to the comment's tenant.
#[allow(
    deprecated,
    reason = "a `TenantId` field is not read as text, so its deltas are not batched"
)]
mod tenant {
    use super::schema::{cb_comments, cb_posts, cb_users};
    use super::{CbPost, CbUser};

    #[autumn_web::model(table = "cb_comments")]
    #[belongs_to(CbPost, fk = post_id, counter_cache = "comment_count", counter_cache_tenant = "tenant_id")]
    #[belongs_to(CbUser, fk = author_id, name = author, counter_cache = "comment_count", counter_cache_tenant = "tenant_id")]
    pub struct CbTenantComment {
        #[id]
        pub id: i64,
        pub tenant_id: String,
        pub post_id: i64,
        pub author_id: i64,
        pub body: String,
        #[default]
        pub created_at: autumn_web::time::civil::DateTime,
    }

    #[autumn_web::repository(CbTenantComment, table = "cb_comments")]
    pub trait CbTenantCommentRepository {}
}

use tenant::{CbTenantCommentRepository as _, NewCbTenantComment, PgCbTenantCommentRepository};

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
        SELECT regexp_replace(query, '(\\$\\d+,)+\\$\\d+', '(ids)', 'g') AS q, SUM(calls) AS calls, SUM(rows) AS rows, \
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
               rows, recs, wal, round(100.0 * wal / GREATEST(w, 1), 1), left(q, 400)) \
        FROM s, t \
    ) x ORDER BY o, k, line";

const TABLES_SQL: &str = "\
    SELECT format('%s seq_scan=%s seq_tup_read=%s idx_scan=%s idx_tup_fetch=%s n_tup_ins=%s n_tup_upd=%s n_tup_del=%s', \
                  relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch, n_tup_ins, n_tup_upd, n_tup_del) AS line \
    FROM pg_stat_user_tables WHERE relname LIKE 'cb\\_%' ORDER BY relname";

/// Every row but the clock's own values, and how many counters are wrong.
const STATE_SQL: &str = "\
    SELECT format('posts=%s md5=%s users=%s md5=%s comments=%s md5=%s wrong counters=%s', \
        (SELECT COUNT(*) FROM cb_posts), \
        (SELECT md5(string_agg(md5(p::text), '' ORDER BY id)) FROM cb_posts p), \
        (SELECT COUNT(*) FROM cb_users), \
        (SELECT md5(string_agg(md5(u::text), '' ORDER BY id)) FROM cb_users u), \
        (SELECT COUNT(*) FROM cb_comments), \
        (SELECT md5(string_agg(md5(concat_ws(':', id, post_id, author_id, body)), '' ORDER BY id)) FROM cb_comments), \
        (SELECT COUNT(*) FROM cb_posts p LEFT JOIN (SELECT post_id, COUNT(*) AS n FROM cb_comments GROUP BY 1) c \
             ON c.post_id = p.id WHERE p.comment_count <> COALESCE(c.n, 0)) \
      + (SELECT COUNT(*) FROM cb_users u LEFT JOIN (SELECT author_id, COUNT(*) AS n FROM cb_comments GROUP BY 1) c \
             ON c.author_id = u.id WHERE u.comment_count <> COALESCE(c.n, 0))) AS line";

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

    fn id(&mut self, n: i64) -> i64 {
        1 + i64::try_from(self.below(u64::try_from(n).expect("fits"))).expect("fits")
    }
}

/// A post and its author, skewed to the low ids.
fn popular(rng: &mut Rng, posts: i64) -> (i64, i64) {
    let post = rng.id(posts).min(rng.id(posts));
    (post, (post + 1) / 2)
}

/// The newest 20 comments of a post.
async fn newest(pool: &Pool, post: i64) -> Vec<i64> {
    let mut conn = pool.get().await.expect("checkout");
    let comments: Vec<CbComment> = cb_comments::table
        .filter(cb_comments::post_id.eq(post))
        .order((cb_comments::created_at.desc(), cb_comments::id.desc()))
        .limit(20)
        .select(CbComment::as_select())
        .load(&mut conn)
        .await
        .expect("newest");
    comments.iter().map(|comment| comment.id).collect()
}

async fn run_actions(
    posts_repo: &PgCbPostRepository,
    comments_repo: &PgCbCommentRepository,
    pool: &Pool,
    posts: i64,
    comments: i64,
) -> String {
    let mut rng = Rng(42);
    let mut pages = String::new();
    for n in 0..ACTIONS {
        let action = rng.below(1_000);
        let id = rng.id(posts);
        let post = posts_repo.find_by_id(id).await.expect("find");
        write!(
            pages,
            "{action}:{id}:{:?}:",
            post.as_ref().map(|p| p.comment_count)
        )
        .expect("string");
        let Some(post) = post else { continue };
        match action {
            750..=969 => {
                let new = NewCbComment {
                    tenant_id: post.tenant_id,
                    post_id: id,
                    author_id: (id + 1) / 2,
                    body: "A new comment. ".repeat(4 + usize::try_from(n % 20).expect("fits")),
                };
                comments_repo.save(&new).await.expect("comment");
            }
            970..=984 => {
                let rows = 10 * 10_u64.pow(u32::try_from(rng.below(3)).expect("fits"));
                let file: Vec<NewCbComment> = (0..rows)
                    .map(|_| {
                        let (post_id, author_id) = popular(&mut rng, posts);
                        NewCbComment {
                            tenant_id: post.tenant_id.clone(),
                            post_id,
                            author_id,
                            body: "An imported comment. ".repeat(4),
                        }
                    })
                    .collect();
                let saved = comments_repo.save_many(&file).await.expect("import");
                write!(pages, "{};", saved.len()).expect("string");
            }
            985..=994 => {
                let count = 10 + rng.below(91);
                let moved: Vec<i64> = (0..count).map(|_| rng.id(comments)).collect();
                let to = UpdateCbComment {
                    post_id: Patch::Set(id),
                    ..Default::default()
                };
                let moved = comments_repo.update_many(&moved, &to).await.expect("move");
                write!(pages, "{};", moved.len()).expect("string");
            }
            _ => write!(pages, "{:?};", newest(pool, id).await).expect("string"),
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

/// The tenant of each post, except that each 50th names a tenant that is not there.
async fn tenants(conn: &mut AsyncPgConnection, parents: &[(i64, i64)]) -> Vec<String> {
    let ids: Vec<String> = parents.iter().map(|(post, _)| post.to_string()).collect();
    lines(
        conn,
        &format!(
            "SELECT CASE WHEN n % 50 = 0 THEN 'nobody' ELSE p.tenant_id END AS line \
             FROM unnest(ARRAY[{}]::bigint[]) WITH ORDINALITY AS x(id, n) \
             JOIN cb_posts p ON p.id = x.id ORDER BY n",
            ids.join(",")
        ),
    )
    .await
}

async fn count(conn: &mut AsyncPgConnection) -> i64 {
    lines(conn, "SELECT MAX(id)::text AS line FROM cb_comments").await[0]
        .parse()
        .expect("a number")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or COUNTER_SAVE_PROFILE_DATABASE_URL"]
async fn counter_bulk_save_profile() {
    let Ok(url) = std::env::var("COUNTER_SAVE_PROFILE_DATABASE_URL") else {
        println!("COUNTER_SAVE_PROFILE_DATABASE_URL is not set: nothing to profile");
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
        let comments = count(&mut conn).await;
        // A new pool for each size: the last one's plans are for other tables.
        let pool: Pool = autumn_web::db::create_pool(&DatabaseConfig {
            url: Some(url.clone()),
            pool_size: 4,
            ..Default::default()
        })
        .expect("pool")
        .expect("a database URL is set");
        let posts_repo = PgCbPostRepository::with_pool_untracked(pool.clone());
        let comments_repo = PgCbCommentRepository::with_pool_untracked(pool.clone());
        let tenant_repo = PgCbTenantCommentRepository::with_pool_untracked(pool.clone());
        conn.batch_execute("CHECKPOINT").await.expect("checkpoint");
        reset(&mut conn).await;
        let pages = run_actions(&posts_repo, &comments_repo, &pool, posts, comments).await;
        println!("\n=== {ACTIONS} actions, POSTS={posts} COMMENTS={comments} ===");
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

        println!("--- one save_many ---");
        let mut rng = Rng(7);
        for batch in BATCHES {
            for kind in ["plain", "tenant"] {
                let parents: Vec<(i64, i64)> =
                    (0..batch).map(|_| popular(&mut rng, posts)).collect();
                // One post in 50 is not in the tenant the row names.
                let tenants = tenants(&mut conn, &parents).await;
                reset(&mut conn).await;
                if kind == "plain" {
                    let rows: Vec<NewCbComment> = parents
                        .iter()
                        .zip(tenants)
                        .map(|(&(post_id, author_id), tenant_id)| NewCbComment {
                            tenant_id: tenant_id.into(),
                            post_id,
                            author_id,
                            body: "One call.".into(),
                        })
                        .collect();
                    comments_repo.save_many(&rows).await.expect("plain");
                } else {
                    let rows: Vec<NewCbTenantComment> = parents
                        .iter()
                        .zip(tenants)
                        .map(|(&(post_id, author_id), tenant_id)| NewCbTenantComment {
                            tenant_id,
                            post_id,
                            author_id,
                            body: "One call.".into(),
                        })
                        .collect();
                    tenant_repo.save_many(&rows).await.expect("tenant");
                }
                let profile = lines(&mut conn, PROFILE_SQL).await;
                println!("rows={batch} {kind}: {}", profile[0]);
                if batch == 1_000 {
                    for line in &profile[1..] {
                        println!("    {line}");
                    }
                }
            }
        }
        println!("{}", lines(&mut conn, STATE_SQL).await[0]);
    }
}
