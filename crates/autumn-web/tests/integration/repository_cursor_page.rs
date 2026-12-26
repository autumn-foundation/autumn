//! Database-level tests for the generated `cursor_page` (keyset pagination).
//!
//! The walk test checks each page against pages computed in Rust, with ties,
//! soft-deleted rows, two tenants and cursors that name no row. The seek test
//! checks that a page read starts at the cursor in the index.
//!
//! **Requires Docker** (testcontainers).

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use autumn_web::pagination::{Cursor, CursorRequest};
use autumn_web::reexports::diesel::{self, QueryableByName, sql_types};
use autumn_web::reexports::diesel_async::{RunQueryDsl, SimpleAsyncConnection};
use autumn_web::tenancy::with_tenant;
use autumn_web::test::TestDb;
use autumn_web::time::Timestamp;

mod schema {
    autumn_web::reexports::diesel::table! {
        cursor_walk_posts (id) {
            id -> Int8,
            title -> Text,
            like_count -> Int4,
            created_at -> Timestamptz,
            tenant_id -> Text,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}

use schema::cursor_walk_posts;

#[autumn_web::model(table = "cursor_walk_posts")]
pub struct CursorWalkPost {
    #[id]
    pub id: i64,
    pub title: String,
    pub like_count: i32,
    pub created_at: Timestamp,
    #[default]
    #[allow(deprecated)]
    pub tenant_id: String,
    #[default]
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

/// A `(created_at, id)` cursor, tenant-scoped, live rows only.
#[autumn_web::repository(
    CursorWalkPost,
    table = "cursor_walk_posts",
    tenant_scoped,
    soft_delete,
    cursor_key = created_at,
    cursor_key_type = autumn_web::time::Timestamp
)]
pub trait CursorWalkNewestRepository {}

/// A `(like_count, id)` cursor over every row.
#[autumn_web::repository(
    CursorWalkPost,
    table = "cursor_walk_posts",
    cursor_key = like_count,
    cursor_key_type = i32
)]
pub trait CursorWalkTopRepository {}

/// A `(title, id)` cursor over every row.
#[autumn_web::repository(
    CursorWalkPost,
    table = "cursor_walk_posts",
    cursor_key = title,
    cursor_key_type = String
)]
pub trait CursorWalkTitleRepository {}

type Pool = autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool<
    autumn_web::RuntimeConnection,
>;

/// A pool of one connection, so each statement runs on the same session.
fn single_connection_pool(url: &str) -> Pool {
    use autumn_web::reexports::diesel_async::pooled_connection::AsyncDieselConnectionManager;
    Pool::builder(AsyncDieselConnectionManager::new(url))
        .max_size(1)
        .build()
        .expect("pool")
}

async fn create_table(pool: &Pool, insert: &str) {
    let mut conn = pool.get().await.expect("connection");
    conn.batch_execute(&format!(
        "DROP TABLE IF EXISTS cursor_walk_posts; \
         CREATE TABLE cursor_walk_posts ( \
             id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, like_count INT NOT NULL, \
             created_at TIMESTAMPTZ NOT NULL, tenant_id TEXT NOT NULL, deleted_at TIMESTAMP NULL); \
         {insert}; \
         CREATE INDEX cursor_walk_posts_newest ON cursor_walk_posts (created_at DESC, id DESC); \
         CREATE INDEX cursor_walk_posts_top ON cursor_walk_posts (like_count DESC, id DESC); \
         ANALYZE cursor_walk_posts"
    ))
    .await
    .expect("table");
}

/// The page `cursor_page` must return: the rows of `sorted` (key and id
/// descending) strictly after the cursor.
fn expected<K: Ord + Clone>(
    sorted: &[(K, i64)],
    after: Option<&(K, i64)>,
    size: usize,
) -> (Vec<i64>, bool) {
    let rest: Vec<i64> = sorted
        .iter()
        .filter(|row| after.is_none_or(|after| *row < after))
        .map(|(_, id)| *id)
        .collect();
    let has_next = rest.len() > size;
    (rest.into_iter().take(size).collect(), has_next)
}

/// Read a page through `$repo` for each cursor in `$cursors`, and walk the
/// whole feed page by page. Compare each page with the expected one.
macro_rules! check_every_cursor {
    ($repo:expr, $sorted:expr, $cursors:expr) => {{
        for size in [1_u32, 3, 10] {
            let page_len = usize::try_from(size).expect("fits");
            for after in &$cursors {
                let token = Cursor::encode(after).expect("token");
                let page = $repo
                    .cursor_page(&CursorRequest::new(Some(token), size))
                    .await
                    .expect("page");
                let ids: Vec<i64> = page.content.iter().map(|post| post.id).collect();
                assert_eq!(
                    (ids, page.has_next),
                    expected(&$sorted, Some(after), page_len),
                    "size {size}, cursor {after:?}"
                );
            }
            let mut walked = Vec::new();
            let mut cursor = None;
            loop {
                let page = $repo
                    .cursor_page(&CursorRequest::new(cursor, size))
                    .await
                    .expect("page");
                walked.extend(page.content.iter().map(|post| post.id));
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            let all: Vec<i64> = $sorted.iter().map(|(_, id)| *id).collect();
            assert_eq!(walked, all, "size {size}: the walk skips or repeats a row");
        }
    }};
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn cursor_page_returns_the_rows_after_the_cursor() {
    let db = TestDb::new().await;
    let pool = single_connection_pool(db.url());
    // 4 timestamps, 5 like counts and 3 titles over 60 rows, so most rows tie.
    create_table(
        &pool,
        "INSERT INTO cursor_walk_posts (title, like_count, created_at, tenant_id, deleted_at) \
         SELECT (ARRAY['', 'a', 'b'])[1 + (n * 5) % 3], (n * 7) % 5 - 2, \
                TIMESTAMPTZ '2026-01-01 00:00:00+00' + ((n * 11) % 4) * INTERVAL '1 microsecond', \
                CASE WHEN n % 3 = 0 THEN 'other' ELSE 'acme' END, \
                CASE WHEN n % 7 = 0 THEN TIMESTAMP '2026-02-01 00:00:00' END \
         FROM generate_series(1, 60) AS n",
    )
    .await;

    let top = PgCursorWalkTopRepository::with_pool_untracked(pool.clone());
    let title = PgCursorWalkTitleRepository::with_pool_untracked(pool.clone());
    let newest = PgCursorWalkNewestRepository::with_pool_untracked(pool.clone());
    let rows = top.find_all().await.expect("rows");
    assert_eq!(rows.len(), 60);

    // Each key with ids that name a row, no row, and one past both ends.
    let ids = [0, 1, 17, 30, 31, 60, 61, i64::MAX, i64::MIN];

    let mut by_likes: Vec<(i32, i64)> = rows.iter().map(|r| (r.like_count, r.id)).collect();
    by_likes.sort_unstable_by(|a, b| b.cmp(a));
    let cursors: Vec<(i32, i64)> = [i32::MIN, -3, -2, -1, 0, 1, 2, 3, i32::MAX]
        .into_iter()
        .flat_map(|key| ids.map(|id| (key, id)))
        .collect();
    check_every_cursor!(top, by_likes, cursors);

    let mut by_title: Vec<(String, i64)> = rows.iter().map(|r| (r.title.clone(), r.id)).collect();
    by_title.sort_unstable_by(|a, b| b.cmp(a));
    let cursors: Vec<(String, i64)> = ["", "a", "aa", "b", "c"]
        .into_iter()
        .flat_map(|key| ids.map(|id| (key.to_owned(), id)))
        .collect();
    check_every_cursor!(title, by_title, cursors);

    for tenant in ["acme", "other", "nobody"] {
        let mut by_time: Vec<(Timestamp, i64)> = rows
            .iter()
            .filter(|r| r.tenant_id == tenant && r.deleted_at.is_none())
            .map(|r| (r.created_at, r.id))
            .collect();
        by_time.sort_unstable_by(|a, b| b.cmp(a));
        let start = Timestamp::from_second(1_767_225_600).expect("2026-01-01");
        let cursors: Vec<(Timestamp, i64)> = (-1..=5_i64)
            .map(|n| Timestamp::from_microsecond(start.as_microsecond() + n).expect("in range"))
            .flat_map(|key| ids.map(|id| (key, id)))
            .collect();
        with_tenant(tenant, async {
            check_every_cursor!(newest, by_time, cursors);
        })
        .await;
    }
}

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = sql_types::BigInt)]
    count: i64,
}

/// Index entries read so far on this session's table.
async fn index_entries_read(pool: &Pool) -> i64 {
    let mut conn = pool.get().await.expect("connection");
    conn.batch_execute("SELECT pg_stat_force_next_flush()")
        .await
        .expect("flush");
    diesel::sql_query(
        "SELECT SUM(idx_tup_read)::bigint AS count FROM pg_stat_user_indexes \
         WHERE relname = 'cursor_walk_posts'",
    )
    .get_result::<Count>(&mut conn)
    .await
    .expect("stats")
    .count
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn cursor_page_starts_at_the_cursor_in_the_index() {
    let db = TestDb::new().await;
    let pool = single_connection_pool(db.url());
    // 20,000 rows. 19,000 of them share one like count.
    create_table(
        &pool,
        "INSERT INTO cursor_walk_posts (title, like_count, created_at, tenant_id) \
         SELECT 'post', GREATEST(n - 19000, 0), \
                TIMESTAMPTZ '2026-01-01 00:00:00+00' + n * INTERVAL '1 second', 'acme' \
         FROM generate_series(1, 20000) AS n",
    )
    .await;
    let start = Timestamp::from_second(1_767_225_600 + 2_000).expect("in range");
    let newest = Cursor::encode(&(start, 2_000_i64)).expect("token");
    let top = Cursor::encode(&(0_i32, 2_000_i64)).expect("token");

    let before = index_entries_read(&pool).await;
    let page = with_tenant(
        "acme",
        PgCursorWalkNewestRepository::with_pool_untracked(pool.clone())
            .cursor_page(&CursorRequest::new(Some(newest), 20)),
    )
    .await
    .expect("page");
    assert_eq!(page.content[0].id, 1_999);
    let read = index_entries_read(&pool).await - before;
    assert!(
        (1..=100).contains(&read),
        "a page of 20 read {read} index entries"
    );

    let before = index_entries_read(&pool).await;
    let page = PgCursorWalkTopRepository::with_pool_untracked(pool.clone())
        .cursor_page(&CursorRequest::new(Some(top), 20))
        .await
        .expect("page");
    assert_eq!(page.content[0].id, 1_999);
    let read = index_entries_read(&pool).await - before;
    assert!(
        (1..=100).contains(&read),
        "a page of 20 inside a run of equal keys read {read} index entries"
    );
}
