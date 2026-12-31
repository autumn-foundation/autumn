//! A `destroy` cascade writes the rows of a soft-delete leaf child in batches.
//!
//! The oracle is the cascade of the same model with a `before_delete` hook that
//! does nothing. A hook keeps the cascade on one reload and one write for each
//! row. Both arms run the same deletes on the same rows, and must leave the same
//! tables: rows, `deleted_at` states and counters. **Requires Docker**.

#![cfg(feature = "db")]

use autumn_web::reexports::diesel::{self, QueryableByName, sql_types};
use autumn_web::reexports::diesel_async::{
    AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection as _,
    pooled_connection::{AsyncDieselConnectionManager, deadpool::Pool},
};
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

mod schema {
    autumn_web::reexports::diesel::table! {
        sb_users (id) {
            id -> Int8,
            name -> Text,
            comment_count -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        sb_posts (id) {
            id -> Int8,
            title -> Text,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        sb_comments (id) {
            id -> Int8,
            post_id -> Nullable<Int8>,
            quoted_post_id -> Nullable<Int8>,
            user_id -> Int8,
            parent_id -> Int8,
            reply_count -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}

/// The models and repositories of one arm, on the shared tables. A comment is a
/// child of a post through two foreign keys, so one delete can reach it twice.
/// It counts on its user and on the comment that it answers.
macro_rules! arm {
    ($arm:ident $($hooks:tt)*) => {
        #[allow(
            dead_code,
            clippy::struct_field_names,
            reason = "the model macro generates more than one arm uses"
        )]
        mod $arm {
            use super::schema::{sb_comments, sb_posts, sb_users};
            use autumn_web::time::civil::DateTime;

            #[autumn_web::model(table = "sb_users")]
            pub struct SbUser {
                #[id]
                pub id: i64,
                pub name: String,
                #[default]
                pub comment_count: i64,
            }

            #[autumn_web::model(table = "sb_comments")]
            #[belongs_to(SbUser, fk = user_id, counter_cache = "comment_count")]
            #[belongs_to(SbComment, fk = parent_id, name = parent, counter_cache = "reply_count")]
            pub struct SbComment {
                #[id]
                pub id: i64,
                pub post_id: Option<i64>,
                pub quoted_post_id: Option<i64>,
                pub user_id: i64,
                pub parent_id: i64,
                #[default]
                pub reply_count: i64,
                #[default]
                pub deleted_at: Option<DateTime>,
            }

            #[autumn_web::repository(SbComment, table = "sb_comments", soft_delete $($hooks)*)]
            pub trait SbCommentRepository {}

            #[derive(Clone, Default)]
            pub struct NoOp;

            impl autumn_web::hooks::MutationHooks for NoOp {
                type Model = SbComment;
                type NewModel = NewSbComment;
                type UpdateModel = UpdateSbComment;
            }

            #[autumn_web::model(table = "sb_posts")]
            pub struct SbPost {
                #[id]
                pub id: i64,
                pub title: String,
                #[default]
                pub deleted_at: Option<DateTime>,
            }

            #[autumn_web::repository(
                SbPost,
                table = "sb_posts",
                soft_delete,
                dependent(PgSbCommentRepository, fk = "post_id", on_delete = destroy),
                dependent(PgSbCommentRepository, fk = "quoted_post_id", on_delete = destroy)
            )]
            pub trait SbPostRepository {}

            /// The same posts, deleted for good.
            pub mod hard {
                use super::super::schema::sb_posts;
                use super::PgSbCommentRepository;

                #[autumn_web::model(table = "sb_posts")]
                pub struct SbHardPost {
                    #[id]
                    pub id: i64,
                    pub title: String,
                }

                #[autumn_web::repository(
                    SbHardPost,
                    table = "sb_posts",
                    dependent(PgSbCommentRepository, fk = "post_id", on_delete = destroy),
                    dependent(PgSbCommentRepository, fk = "quoted_post_id", on_delete = destroy)
                )]
                pub trait SbHardPostRepository {}
            }

            pub async fn run(pool: &super::DbPool, delete: super::Delete) {
                use hard::SbHardPostRepository as _;
                let soft = PgSbPostRepository::with_pool_untracked(pool.clone());
                let hard = hard::PgSbHardPostRepository::with_pool_untracked(pool.clone());
                match delete {
                    super::Delete::Soft(id) => soft.delete_by_id(id).await.expect("soft"),
                    super::Delete::Hard(id) => hard.delete_by_id(id).await.expect("hard"),
                    super::Delete::SoftMany(ids) => {
                        soft.delete_many(ids).await.expect("soft many");
                    }
                    super::Delete::HardMany(ids) => {
                        hard.delete_many(ids).await.expect("hard many");
                    }
                }
            }
        }
    };
}

arm!(batched);
arm!(per_row, hooks = NoOp);

type DbPool = Pool<AsyncPgConnection>;

#[derive(Clone, Copy, Debug)]
pub enum Delete {
    Soft(i64),
    Hard(i64),
    SoftMany(&'static [i64]),
    HardMany(&'static [i64]),
}

const DDL: &str = "\
    CREATE TABLE sb_users (id BIGSERIAL PRIMARY KEY, name TEXT NOT NULL, comment_count BIGINT NOT NULL DEFAULT 0); \
    CREATE TABLE sb_posts (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, deleted_at TIMESTAMP NULL); \
    CREATE TABLE sb_comments ( \
        id BIGSERIAL PRIMARY KEY, \
        post_id BIGINT NULL REFERENCES sb_posts(id), \
        quoted_post_id BIGINT NULL REFERENCES sb_posts(id), \
        user_id BIGINT NOT NULL REFERENCES sb_users(id), \
        parent_id BIGINT NOT NULL, \
        reply_count BIGINT NOT NULL DEFAULT 0, \
        deleted_at TIMESTAMP NULL)";

/// 8 posts with 700 comments, and post 9 with 2,500: more than two batches.
/// Some post keys are NULL, half of the
/// comments answer no other one (`parent_id` 0), 15% of the comments are already deleted, and
/// both counters start at the count of their live rows.
const SEED: &str = "\
    TRUNCATE sb_comments, sb_posts, sb_users; \
    SELECT setseed(0.42); \
    INSERT INTO sb_users (id, name) SELECT g, 'user ' || g FROM generate_series(1, 5) g; \
    INSERT INTO sb_posts (id, title) SELECT g, 'post ' || g FROM generate_series(1, 9) g; \
    INSERT INTO sb_comments (id, post_id, quoted_post_id, user_id, parent_id, deleted_at) \
    SELECT g, \
           CASE WHEN g > 700 THEN 9 WHEN random() < 0.9 THEN 1 + floor(random() * 8) END, \
           CASE WHEN random() < 0.3 THEN 1 + floor(random() * 9) END, \
           1 + floor(random() * 5), \
           CASE WHEN random() < 0.5 THEN 1 + floor(random() * 700) ELSE 0 END, \
           CASE WHEN random() < 0.15 THEN TIMESTAMP '2026-01-01' END \
    FROM generate_series(1, 3200) g ORDER BY random(); \
    UPDATE sb_users u SET comment_count = \
        (SELECT COUNT(*) FROM sb_comments c WHERE c.user_id = u.id AND c.deleted_at IS NULL); \
    UPDATE sb_comments p SET reply_count = \
        (SELECT COUNT(*) FROM sb_comments c WHERE c.parent_id = p.id AND c.deleted_at IS NULL)";

#[derive(QueryableByName)]
struct Line {
    #[diesel(sql_type = sql_types::Text)]
    line: String,
}

/// Every row of the three tables. A `deleted_at` that the cascade wrote is the
/// clock's value, so it reads `new`.
async fn state(conn: &mut AsyncPgConnection) -> Vec<String> {
    let rows: Vec<Line> = diesel::sql_query(
        "SELECT 'user ' || id || ' ' || comment_count AS line FROM sb_users \
         UNION ALL SELECT 'post ' || id || ' ' || (deleted_at IS NULL) FROM sb_posts \
         UNION ALL SELECT concat_ws(' ', 'comment', id, reply_count, \
             CASE WHEN deleted_at = '2026-01-01' THEN 'old' WHEN deleted_at IS NOT NULL THEN 'new' END) \
         FROM sb_comments ORDER BY line",
    )
    .load(conn)
    .await
    .expect("state");
    rows.into_iter().map(|row| row.line).collect()
}

/// How many statements marked the comments of post 9. The rows that one
/// statement writes share their `cmin`.
async fn writes(conn: &mut AsyncPgConnection) -> i64 {
    #[derive(QueryableByName)]
    struct Count {
        #[diesel(sql_type = sql_types::BigInt)]
        n: i64,
    }
    diesel::sql_query(
        "SELECT COUNT(DISTINCT cmin::text) AS n FROM sb_comments \
         WHERE deleted_at > '2026-01-01' AND post_id = 9",
    )
    .get_result::<Count>(conn)
    .await
    .expect("count")
    .n
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_soft_delete_leaf_cascade_leaves_what_the_per_row_cascade_leaves() {
    let container = Postgres::default().start().await.expect("container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(4).build().expect("pool");
    let mut conn = pool.get().await.expect("conn");
    conn.batch_execute(DDL).await.expect("ddl");

    for delete in [
        Delete::Soft(3),
        Delete::Hard(3),
        Delete::Soft(9),
        Delete::Hard(9),
        Delete::SoftMany(&[2, 5, 9]),
        Delete::HardMany(&[2, 5, 9]),
    ] {
        conn.batch_execute(SEED).await.expect("seed");
        let before = state(&mut conn).await;
        batched::run(&pool, delete).await;
        let batched = state(&mut conn).await;
        assert_ne!(batched, before, "{delete:?} changes rows");
        if matches!(delete, Delete::Soft(9)) {
            assert_eq!(writes(&mut conn).await, 3, "one write per 1,000 rows");
        }

        conn.batch_execute(SEED).await.expect("seed");
        per_row::run(&pool, delete).await;
        assert_eq!(batched, state(&mut conn).await, "{delete:?}");
    }
}
