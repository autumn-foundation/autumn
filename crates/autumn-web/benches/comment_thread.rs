//! Reads and writes comment threads through `#[commentable]` on Postgres, so
//! the per-request framework cost of a page with comments can be profiled.
//!
//! Every iteration is a short stretch of traffic on a blog: four visitors
//! open a post's comments (`comment_thread_page` with the default page size),
//! then one of them posts a comment and another replies to it
//! (`add_comment`: the parent lock, for a reply the depth walk, the insert
//! with the author's name, and `+1` on the post's `comment_count`).
//! Traffic moves over 40 posts. Most have nine comments; every eighth has a
//! long thread, whose first page is full and so also reads whether a next page
//! exists.
//!
//! The tables are the ones `autumn generate scaffold … comments:commentable`
//! writes, with both indexes. The repository is built with
//! `with_pool_untracked` on a pool from `db::create_pool`, the constructor a
//! production app uses.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! its own three tables in the `public` schema of that database, so point it
//! at a scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every comment was counted: it is a
//! workload to point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench comment_thread
//! BIN=$(find target/release/deps -maxdepth 1 -name "comment_thread-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per round (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --rounds 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --rounds 200
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --rounds 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --rounds 80
//! ```
//!
//! `--rounds N` runs N rounds after a fixed 40-round warm-up, which visits
//! every post once.

use std::hint::black_box;

use autumn_web::commentable::DEFAULT_THREAD_PAGE_SIZE;
use autumn_web::config::DatabaseConfig;
use diesel_async::{RunQueryDsl as _, SimpleAsyncConnection as _};

const WARMUP: u64 = 40;

/// Posts the traffic moves over.
const POSTS: i64 = 40;

/// Commenters.
const USERS: i64 = 50;

/// Page views per round.
const VIEWS: i64 = 4;

mod schema {
    autumn_web::reexports::diesel::table! {
        bolt_thread_users (id) {
            id -> Int8,
            username -> Text,
        }
    }

    autumn_web::reexports::diesel::table! {
        bolt_thread_posts (id) {
            id -> Int8,
            title -> Text,
            comment_count -> Int8,
        }
    }
}
use schema::{bolt_thread_posts, bolt_thread_users};

#[autumn_web::model(table = "bolt_thread_users")]
pub struct BoltThreadUser {
    #[id]
    pub id: i64,
    pub username: String,
}

#[autumn_web::model(table = "bolt_thread_posts")]
#[commentable(by = BoltThreadUser, table = bolt_thread_comments, author_name = username)]
pub struct BoltThreadPost {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub comment_count: i64,
}

#[autumn_web::repository(BoltThreadPost, table = "bolt_thread_posts")]
pub trait BoltThreadPostRepository {}

/// The scaffold's shared comments table and its two indexes, then the seeded
/// threads: six top-level comments and three replies on a post, or 70 and 35
/// on every eighth one.
const SETUP: &str = "\
    DROP TABLE IF EXISTS bolt_thread_comments, bolt_thread_posts, bolt_thread_users CASCADE; \
    CREATE TABLE bolt_thread_users ( \
        id BIGSERIAL PRIMARY KEY, \
        username TEXT NOT NULL \
    ); \
    CREATE TABLE bolt_thread_posts ( \
        id BIGSERIAL PRIMARY KEY, \
        title TEXT NOT NULL, \
        comment_count BIGINT NOT NULL DEFAULT 0 \
    ); \
    CREATE TABLE bolt_thread_comments ( \
        id BIGSERIAL PRIMARY KEY, \
        commentable_type TEXT NOT NULL, \
        commentable_id BIGINT NOT NULL, \
        parent_id BIGINT REFERENCES bolt_thread_comments (id) ON DELETE CASCADE, \
        author_id BIGINT NOT NULL, \
        body TEXT NOT NULL, \
        created_at TIMESTAMP NOT NULL DEFAULT NOW(), \
        deleted_at TIMESTAMP \
    ); \
    CREATE INDEX bolt_thread_comments_thread_idx \
        ON bolt_thread_comments (commentable_type, commentable_id, created_at, id); \
    CREATE INDEX bolt_thread_comments_parent_id_idx ON bolt_thread_comments (parent_id); \
    INSERT INTO bolt_thread_users (username) \
        SELECT 'reader' || g FROM generate_series(1, 50) AS g; \
    INSERT INTO bolt_thread_posts (title) \
        SELECT 'post ' || g FROM generate_series(1, 40) AS g; \
    INSERT INTO bolt_thread_comments \
            (commentable_type, commentable_id, author_id, body, created_at) \
        SELECT 'BoltThreadPost', p, 1 + (p * 7 + k) % 50, \
               repeat('I read this twice and learned something. ', 1 + k % 4), \
               TIMESTAMP '2026-01-01' + (k * 40 + p) * INTERVAL '1 minute' \
          FROM generate_series(1, 40) AS p, \
               LATERAL generate_series(1, CASE WHEN p % 8 = 0 THEN 70 ELSE 6 END) AS k \
         ORDER BY k, p; \
    INSERT INTO bolt_thread_comments \
            (commentable_type, commentable_id, parent_id, author_id, body, created_at) \
        SELECT commentable_type, commentable_id, id, 1 + id % 50, 'Same here, thank you!', \
               created_at + INTERVAL '30 seconds' \
          FROM bolt_thread_comments WHERE id % 2 = 0 ORDER BY id; \
    UPDATE bolt_thread_posts AS p SET comment_count = \
        (SELECT COUNT(*) FROM bolt_thread_comments AS c WHERE c.commentable_id = p.id); \
    ANALYZE bolt_thread_users, bolt_thread_posts, bolt_thread_comments;";

/// `count` rounds of traffic. Returns the number of comments the page views
/// showed at the top level.
async fn traffic(repo: &PgBoltThreadPostRepository, from: i64, count: u64) -> usize {
    let mut shown = 0;
    for i in 0..i64::try_from(count).unwrap_or(0) {
        let n = from + i;
        // Each round reads four different posts and writes to the first one.
        // Every post is written to in turn.
        for view in 0..VIEWS {
            let page = repo
                .comment_thread_page(1 + (n + view * 11) % POSTS, None, DEFAULT_THREAD_PAGE_SIZE)
                .await
                .expect("the thread must load");
            shown += black_box(page).nodes.len();
        }
        let post = 1 + n % POSTS;
        let comment = repo
            .add_comment(post, 1 + n % USERS, "What about the other case?", None)
            .await
            .expect("the comment must commit");
        let reply = repo
            .add_comment(
                post,
                1 + (n + 1) % USERS,
                "It works the same way.",
                Some(comment.id),
            )
            .await
            .expect("the reply must commit");
        black_box(reply);
    }
    shown
}

#[derive(diesel::QueryableByName)]
struct Counts {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    counted: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    stored: i64,
}

fn main() {
    let rounds: u64 = std::env::args()
        .position(|a| a == "--rounds")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a scratch Postgres");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let (shown, counts) = rt.block_on(async {
        let config = DatabaseConfig {
            url: Some(url),
            ..DatabaseConfig::default()
        };
        let pool = autumn_web::db::create_pool(&config)
            .expect("pool must build")
            .expect("a database URL is configured");
        {
            let mut conn = pool.get().await.expect("connect to Postgres");
            conn.batch_execute(SETUP)
                .await
                .expect("create bench tables");
        }

        let repo = PgBoltThreadPostRepository::with_pool_untracked(pool.clone());
        traffic(&repo, 0, WARMUP).await;
        let shown = traffic(&repo, 0, rounds).await;

        let mut conn = pool.get().await.expect("connect to Postgres");
        let counts = diesel::sql_query(
            "SELECT (SELECT SUM(comment_count)::BIGINT FROM bolt_thread_posts) AS counted, \
                    (SELECT COUNT(*) FROM bolt_thread_comments) AS stored",
        )
        .get_result::<Counts>(&mut conn)
        .await
        .expect("count comments");
        (shown, counts)
    });

    assert_eq!(
        counts.counted, counts.stored,
        "every comment moved its post's counter"
    );
    println!(
        "{rounds} rounds showed {shown} top-level comments; {} comments stored",
        counts.stored
    );
}
