//! Profile of the generated `cursor_page` on a feed workload.
//!
//! Workload: 460 readers of a social app, on a seeded fixture
//! (`docs/perf/cursor-page/fixture.sql`) at three sizes. They scroll the
//! newest feed or the most-liked feed, open posts and write posts. After them,
//! one API client pulls the latest 20,000 posts. Then one page read at each of a few
//! depths shows how a page read scales.
//!
//! It prints `pg_stat_statements` and table counters, and a hash of every page
//! returned. `docs/perf/cursor-page/README.md` holds the results.
//!
//! It needs a Postgres 16 with `shared_preload_libraries = pg_stat_statements`,
//! and does nothing without its URL:
//!
//! ```text
//! CURSOR_PROFILE_DATABASE_URL=postgres://… cargo test -p autumn-web \
//!   --features test-support --test integration_tests cursor_page_profile \
//!   -- --ignored --nocapture
//! ```

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use autumn_web::pagination::{Cursor, CursorRequest};
use autumn_web::reexports::diesel::{self, QueryableByName, sql_types};
use autumn_web::reexports::diesel_async::pooled_connection::AsyncDieselConnectionManager;
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use autumn_web::reexports::diesel_async::{
    AsyncConnection, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
};
use autumn_web::time::Timestamp;

const FIXTURE: &str = include_str!("../../../../docs/perf/cursor-page/fixture.sql");
const TIERS: [i64; 3] = [50_000, 200_000, 800_000];

mod schema {
    autumn_web::reexports::diesel::table! {
        cp_posts (id) {
            id -> Int8,
            author_id -> Int8,
            title -> Text,
            body -> Nullable<Text>,
            like_count -> Int4,
            created_at -> Timestamptz,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}

/// One feed over `cp_posts`: a model and its repository. Each feed has its own
/// model, because a model has one soft-delete repository.
macro_rules! feed {
    ($(#[$doc:meta])* $name:ident, $($cursor:tt)*) => {
        $(#[$doc])*
        #[allow(dead_code, reason = "the profile uses a part of the generated model")]
        mod $name {
            use super::schema::cp_posts;
            use autumn_web::time::Timestamp;

            #[autumn_web::model(table = "cp_posts")]
            pub struct FeedPost {
                #[id]
                pub id: i64,
                pub author_id: i64,
                pub title: String,
                pub body: Option<String>,
                pub like_count: i32,
                pub created_at: Timestamp,
                #[default]
                pub deleted_at: Option<autumn_web::time::civil::DateTime>,
            }

            #[autumn_web::repository(FeedPost, table = "cp_posts", soft_delete, $($cursor)*)]
            pub trait FeedPostRepository {}
        }
    };
}

feed!(
    /// The newest feed: a `(created_at, id)` cursor.
    newest,
    cursor_key = created_at,
    cursor_key_type = autumn_web::time::Timestamp
);
feed!(
    /// The most-liked feed: a `(like_count, id)` cursor, with many ties.
    top,
    cursor_key = like_count,
    cursor_key_type = i32
);
feed!(
    /// The newest feed with the `id`-only cursor.
    id_only,
    cursor_key = created_at
);

use id_only::FeedPostRepository as _;
use newest::FeedPostRepository as _;
use top::FeedPostRepository as _;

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
               temp_blks_written AS temp, wal_bytes::bigint AS wal \
        FROM pg_stat_statements \
        WHERE toplevel AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
          AND query !~* 'pg_stat_|pg_catalog' \
    ), t AS (SELECT SUM(buffers) AS b, SUM(calls) AS c, SUM(wal) AS w, SUM(temp) AS tmp FROM s) \
    SELECT line FROM ( \
        SELECT 0 AS o, 0::numeric AS k, \
               format('TOTAL calls=%s buffers=%s temp=%s wal_bytes=%s', c, b, tmp, w) AS line FROM t \
        UNION ALL \
        SELECT 1, -buffers, format('buffers=%s (%s%%) disk=%s calls=%s (%s%%) rows=%s | %s', \
               buffers, round(100.0 * buffers / b, 1), disk, calls, round(100.0 * calls / c, 1), \
               rows, regexp_replace(q, '\"cp_posts\"\\.', '', 'g')) \
        FROM s, t \
    ) x ORDER BY o, k, line";

const TABLES_SQL: &str = "\
    SELECT format('%s seq_scan=%s seq_tup_read=%s idx_scan=%s idx_tup_fetch=%s', \
                  relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch) AS line \
    FROM pg_stat_user_tables WHERE relname = 'cp_posts' \
    UNION ALL \
    SELECT format('%s idx_scan=%s idx_tup_read=%s', indexrelname, idx_scan, idx_tup_read) \
    FROM pg_stat_user_indexes WHERE relname = 'cp_posts'";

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

    /// The pages one reader loads: each one leads to the next 70% of the
    /// time, and one reader in ten scrolls 50 pages.
    const fn pages(&mut self) -> u64 {
        if self.below(10) == 0 {
            return 50;
        }
        let mut pages = 1;
        while pages < 50 && self.below(100) < 70 {
            pages += 1;
        }
        pages
    }
}

/// FNV-1a over the ids of every page, and whether another page follows.
struct Hash(u64);

impl Hash {
    fn add(&mut self, value: i64) {
        for byte in value.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
        }
    }
}

/// Scroll up to `$pages` pages of `$size` through `$repo`. Expands to the ids
/// of the last page and the number of pages read.
macro_rules! scroll {
    ($repo:expr, $size:expr, $pages:expr, $hash:expr) => {{
        let mut cursor = None;
        let mut read = 0_u64;
        let mut ids: Vec<i64> = Vec::new();
        while read < $pages {
            let page = $repo
                .cursor_page(&CursorRequest::new(cursor, $size))
                .await
                .expect("page");
            read += 1;
            ids = page.content.iter().map(|post| post.id).collect();
            for &id in &ids {
                $hash.add(id);
            }
            $hash.add(i64::from(page.has_next));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        (ids, read)
    }};
}

async fn reset(conn: &mut AsyncPgConnection) {
    conn.batch_execute("CHECKPOINT").await.expect("checkpoint");
    lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
    lines(conn, "SELECT pg_stat_reset()::text AS line").await;
}

async fn run_readers(
    newest: &newest::PgFeedPostRepository,
    top: &top::PgFeedPostRepository,
    hash: &mut Hash,
) -> u64 {
    let mut rng = Rng(42);
    let mut pages = 0;
    for reader in 0..460_u64 {
        let depth = rng.pages();
        let (ids, read) = match reader {
            n if n % 4 == 0 => scroll!(top, 20, depth, hash),
            _ => scroll!(newest, 20, depth, hash),
        };
        pages += read;
        for _ in 0..rng.below(4) {
            let pick = usize::try_from(rng.below(ids.len() as u64)).expect("fits");
            let post = newest.find_by_id(ids[pick]).await.expect("open");
            hash.add(post.expect("live post").id);
        }
        if rng.below(5) == 0 {
            let seconds = 1_796_000_000 + i64::try_from(reader).expect("fits");
            newest
                .save(&newest::NewFeedPost {
                    author_id: 7,
                    title: format!("New from reader {reader}"),
                    body: Some("A short note.".to_owned()),
                    like_count: 0,
                    created_at: Timestamp::from_second(seconds).expect("in range"),
                })
                .await
                .expect("write");
        }
    }
    pages
}

/// One page of 20 from `depth` rows down each feed: the cursor is the row at
/// that offset. Warm: the page is read once before the reset.
async fn scaling(pool: &Pool, conn: &mut AsyncPgConnection, posts: i64) {
    let newest = newest::PgFeedPostRepository::with_pool_untracked(pool.clone());
    let top = top::PgFeedPostRepository::with_pool_untracked(pool.clone());
    let id_only = id_only::PgFeedPostRepository::with_pool_untracked(pool.clone());
    for depth in [20, posts / 100, posts / 10, posts / 2] {
        let at = |key: &str, column: &str| {
            format!(
                "SELECT {column} AS line FROM cp_posts WHERE deleted_at IS NULL \
                 ORDER BY {key} DESC, id DESC OFFSET {depth} LIMIT 1"
            )
        };
        let id = |line: &str| line.parse::<i64>().expect("id");
        let seconds = "extract(epoch FROM created_at)::bigint::text";
        let newest_at =
            Timestamp::from_second(id(&lines(conn, &at("created_at", seconds)).await[0]))
                .expect("in range");
        let newest_id = id(&lines(conn, &at("created_at", "id::text")).await[0]);
        let likes: i32 = lines(conn, &at("like_count", "like_count::text")).await[0]
            .parse()
            .expect("likes");
        let top_id = id(&lines(conn, &at("like_count", "id::text")).await[0]);
        let newest_token = Cursor::encode(&(newest_at, newest_id)).expect("token");
        let top_token = Cursor::encode(&(likes, top_id)).expect("token");
        let id_token = Cursor::encode(&newest_id).expect("token");
        macro_rules! measure {
            ($label:expr, $repo:expr, $token:expr) => {{
                let request = CursorRequest::new(Some($token), 20);
                $repo.cursor_page(&request).await.expect("warm");
                lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
                $repo.cursor_page(&request).await.expect("page");
                let total = lines(conn, PROFILE_SQL).await.remove(0);
                println!("scaling posts={posts} depth={depth} {}: {total}", $label);
            }};
        }
        measure!("newest", newest, newest_token);
        measure!("most liked", top, top_token);
        measure!("newest, id-only cursor", id_only, id_token);
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or CURSOR_PROFILE_DATABASE_URL"]
async fn cursor_page_profile() {
    let Ok(url) = std::env::var("CURSOR_PROFILE_DATABASE_URL") else {
        println!("CURSOR_PROFILE_DATABASE_URL is not set: nothing to profile");
        return;
    };
    let mut conn = AsyncPgConnection::establish(&url)
        .await
        .expect("side connection");
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .expect("extension");

    for posts in TIERS {
        // `VACUUM` and `CHECKPOINT` cannot run in the implicit transaction of
        // a multi-statement string, so send the fixture one statement at a time.
        let fixture = FIXTURE.replace("{POSTS}", &posts.to_string());
        for statement in fixture.split(";\n").filter(|s| !s.trim().is_empty()) {
            conn.batch_execute(statement)
                .await
                .unwrap_or_else(|e| panic!("{e}: {statement}"));
        }
        // A new pool for each tier: its cached statements belong to one table.
        let pool: Pool = DeadPool::builder(AsyncDieselConnectionManager::new(&url))
            .max_size(1)
            .build()
            .expect("pool");
        let newest = newest::PgFeedPostRepository::with_pool_untracked(pool.clone());
        let top = top::PgFeedPostRepository::with_pool_untracked(pool.clone());
        reset(&mut conn).await;
        let mut hash = Hash(0xCBF2_9CE4_8422_2325);
        let pages = run_readers(&newest, &top, &mut hash).await;
        println!("\n=== POSTS={posts} ===");
        println!(
            "460 readers, {pages} pages: {}",
            lines(&mut conn, PROFILE_SQL).await[0]
        );
        // The API client: the latest 20,000 posts, 100 at a time.
        let (_, pulled) = scroll!(newest, 100, 200, hash);
        println!(
            "then the API client, {pulled} pages; both, hash of every page {:016x}:",
            hash.0
        );
        tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
        for line in lines(&mut conn, PROFILE_SQL).await {
            println!("{line}");
        }
        for line in lines(&mut conn, TABLES_SQL).await {
            println!("{line}");
        }
        scaling(&pool, &mut conn, posts).await;
    }
}
