//! Writes comments through a counter-cached `#[repository]` on Postgres, so the
//! per-write framework cost of `#[belongs_to(Post, counter_cache)]` can be
//! profiled.
//!
//! Every iteration is the life of one comment on a blog post: it is posted
//! (`save`, the insert plus `+1` on the post's `comment_count`), edited
//! (`update` of the body, which reads the comment's current post under a row
//! lock and then moves no counter), and deleted (`delete_by_id` on a
//! `soft_delete` repository, `-1` resolved through the still-live comment).
//! Comments spread over 20 posts, so the counter rows are shared the way they
//! are on a real front page.
//!
//! The repository is built with `with_pool_untracked` on a pool from
//! `db::create_pool`, the constructor a production app uses.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! its own two tables in the `public` schema of that database, so point it at
//! a scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that the counters ended where they started:
//! it is a workload to point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench repository_counter_cache
//! BIN=$(find target/release/deps -maxdepth 1 -name "repository_counter_cache-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per comment (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --comments 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --comments 300
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --comments 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --comments 100
//! ```
//!
//! `--comments N` posts, edits and deletes N comments after a fixed
//! 10-comment warm-up.

use std::hint::black_box;

use autumn_web::config::DatabaseConfig;
use autumn_web::hooks::Patch;
use diesel_async::{RunQueryDsl as _, SimpleAsyncConnection as _};

const WARMUP: u64 = 10;

/// Posts the comments spread over.
const POSTS: i64 = 20;

mod schema {
    autumn_web::reexports::diesel::table! {
        bolt_bench_posts (id) {
            id -> Int8,
            title -> Text,
            comment_count -> Int8,
        }
    }

    autumn_web::reexports::diesel::table! {
        bolt_bench_comments (id) {
            id -> Int8,
            body -> Text,
            post_id -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}
use schema::{bolt_bench_comments, bolt_bench_posts};

#[autumn_web::model(table = "bolt_bench_posts")]
pub struct BoltBenchPost {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub comment_count: i64,
}

#[autumn_web::model(table = "bolt_bench_comments")]
#[belongs_to(BoltBenchPost, fk = post_id, counter_cache = "comment_count")]
pub struct BenchComment {
    #[id]
    pub id: i64,
    pub body: String,
    pub post_id: i64,
    #[default]
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(BenchComment, table = "bolt_bench_comments", soft_delete)]
pub trait BenchCommentRepository {}

/// Post, edit and delete `count` comments.
async fn comment_lifecycle(repo: &PgBenchCommentRepository, from: i64, count: u64) {
    for i in 0..i64::try_from(count).unwrap_or(0) {
        let n = from + i;
        let posted = repo
            .save(&NewBenchComment {
                body: format!("comment {n}: first!"),
                post_id: 1 + n % POSTS,
            })
            .await
            .expect("post must commit");
        let edited = repo
            .update(
                posted.id,
                &UpdateBenchComment {
                    body: Patch::Set(format!("comment {n}: first! (edited)")),
                    ..Default::default()
                },
            )
            .await
            .expect("edit must commit");
        repo.delete_by_id(edited.id)
            .await
            .expect("delete must commit");
        black_box(edited.id);
    }
}

#[derive(diesel::QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

fn main() {
    let comments: u64 = std::env::args()
        .position(|a| a == "--comments")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a scratch Postgres");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let (total, deleted) = rt.block_on(async {
        let config = DatabaseConfig {
            url: Some(url),
            ..DatabaseConfig::default()
        };
        let pool = autumn_web::db::create_pool(&config)
            .expect("pool must build")
            .expect("a database URL is configured");
        {
            let mut conn = pool.get().await.expect("connect to Postgres");
            conn.batch_execute(
                "DROP TABLE IF EXISTS bolt_bench_comments, bolt_bench_posts CASCADE; \
                 CREATE TABLE bolt_bench_posts ( \
                    id BIGSERIAL PRIMARY KEY, \
                    title TEXT NOT NULL, \
                    comment_count BIGINT NOT NULL DEFAULT 0 \
                 ); \
                 CREATE TABLE bolt_bench_comments ( \
                    id BIGSERIAL PRIMARY KEY, \
                    body TEXT NOT NULL, \
                    post_id BIGINT NOT NULL REFERENCES bolt_bench_posts (id), \
                    deleted_at TIMESTAMP \
                 ); \
                 CREATE INDEX bolt_bench_comments_post_id_idx ON bolt_bench_comments (post_id); \
                 INSERT INTO bolt_bench_posts (title) \
                    SELECT 'post ' || g FROM generate_series(1, 20) AS g;",
            )
            .await
            .expect("create bench tables");
        }

        let repo = PgBenchCommentRepository::with_pool_untracked(pool.clone());
        comment_lifecycle(&repo, 0, WARMUP).await;
        comment_lifecycle(&repo, 1_000_000, comments).await;

        let mut conn = pool.get().await.expect("connect to Postgres");
        let total = diesel::sql_query(
            "SELECT COALESCE(SUM(comment_count), 0)::BIGINT AS n FROM bolt_bench_posts",
        )
        .get_result::<Count>(&mut conn)
        .await
        .expect("sum counters")
        .n;
        let deleted = diesel::sql_query(
            "SELECT COUNT(*) AS n FROM bolt_bench_comments WHERE deleted_at IS NOT NULL",
        )
        .get_result::<Count>(&mut conn)
        .await
        .expect("count deleted comments")
        .n;
        (total, deleted)
    });

    assert_eq!(total, 0, "every posted comment was deleted again");
    assert_eq!(
        u64::try_from(deleted).unwrap_or(0),
        WARMUP + comments,
        "every comment was soft-deleted"
    );
    println!("posted, edited and deleted {deleted} comments");
}
