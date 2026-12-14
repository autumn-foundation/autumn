//! A ledgered table must not be mutated by a framework write path that records
//! no revision (issue #2319).
//!
//! Counter-cache upkeep, `dependent(.., delete_all | nullify)` cascades,
//! `#[votable]` and `#[commentable]` writes, and an unledgered repository on
//! a ledgered table write raw SQL with no revision. Each path must refuse with
//! a typed error and leave the table and its chain unchanged.
//!
//! Hand-written SQL is out of reach. `ledger_verify` must report it as
//! `LiveStateMismatch`, with no false positive on the refused paths, nor on a
//! row whose time columns moved from `chrono` to `jiff` unchanged.
//!
//! Run: `cargo test -p autumn-web --features "sqlite,test-support" --test sqlite_ledger_out_of_band`.
#![cfg(feature = "sqlite")]
#![allow(clippy::must_use_candidate, clippy::missing_const_for_fn)]

use autumn_web::config::DatabaseConfig;
use autumn_web::db::{RuntimeConnection, create_pool};
use autumn_web::ledger::LedgerError;
use autumn_web::reexports::{diesel, diesel_async};
use autumn_web::time::civil;
use diesel_async::SimpleAsyncConnection as _;
use diesel_async::pooled_connection::deadpool::Pool;

type SqlitePool = Pool<RuntimeConnection>;

mod schema {
    autumn_web::reexports::diesel::table! {
        lgo_posts (id) {
            id -> Int8,
            title -> Text,
            comment_count -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_comments (id) {
            id -> Int8,
            post_id -> Int8,
            body -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_plain_posts (id) {
            id -> Int8,
            title -> Text,
            comment_count -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_plain_comments (id) {
            id -> Int8,
            post_id -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_del_parents (id) {
            id -> Int8,
            name -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_del_children (id) {
            id -> Int8,
            parent_id -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_nul_parents (id) {
            id -> Int8,
            name -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_nul_children (id) {
            id -> Int8,
            parent_id -> Nullable<Int8>,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_shadow_parents (id) {
            id -> Int8,
            name -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_users (id) {
            id -> Int8,
            name -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_vote_posts (id) {
            id -> Int8,
            title -> Text,
            score -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_like_posts (id) {
            id -> Int8,
            title -> Text,
            like_count -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_notes (id) {
            id -> Int8,
            title -> Text,
            comment_count -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_stamps (id) {
            id -> Int8,
            at -> TimestamptzSqlite,
            maybe_at -> Nullable<TimestamptzSqlite>,
            local -> Timestamp,
            day -> Date,
            clock -> Time,
            maybe_clock -> Nullable<Time>,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        lgo_note_comments (id) {
            id -> Int8,
            commentable_type -> Text,
            commentable_id -> Int8,
            parent_id -> Nullable<Int8>,
            author_id -> Int8,
            body -> Text,
            created_at -> Timestamp,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}

use schema::{
    lgo_comments, lgo_del_children, lgo_del_parents, lgo_like_posts, lgo_note_comments, lgo_notes,
    lgo_nul_children, lgo_nul_parents, lgo_plain_comments, lgo_plain_posts, lgo_posts,
    lgo_shadow_parents, lgo_stamps, lgo_users, lgo_vote_posts,
};

// ── counter cache on a ledgered parent ───────────────────────────────

#[autumn_web::model(table = "lgo_posts")]
pub struct LgoPost {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub comment_count: i64,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(LgoPost, table = "lgo_posts", soft_delete, ledgered = true)]
pub trait LgoPostRepository {}

#[autumn_web::model(table = "lgo_comments")]
#[belongs_to(LgoPost, fk = post_id, counter_cache)]
pub struct LgoComment {
    #[id]
    pub id: i64,
    pub post_id: i64,
    pub body: String,
}

#[autumn_web::repository(LgoComment, table = "lgo_comments")]
pub trait LgoCommentRepository {}

// ── the same paths on tables that are not ledgered ──────────────────

#[autumn_web::model(table = "lgo_plain_posts")]
pub struct LgoPlainPost {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub comment_count: i64,
}

#[autumn_web::repository(LgoPlainPost, table = "lgo_plain_posts")]
pub trait LgoPlainPostRepository {}

#[autumn_web::model(table = "lgo_plain_comments")]
#[belongs_to(LgoPlainPost, fk = post_id, counter_cache = "comment_count")]
pub struct LgoPlainComment {
    #[id]
    pub id: i64,
    pub post_id: i64,
}

#[autumn_web::repository(LgoPlainComment, table = "lgo_plain_comments")]
pub trait LgoPlainCommentRepository {}

// ── delete_all cascade into a ledgered child ─────────────────────────

#[autumn_web::model(table = "lgo_del_children")]
pub struct LgoDelChild {
    #[id]
    pub id: i64,
    pub parent_id: i64,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(LgoDelChild, table = "lgo_del_children", soft_delete, ledgered = true)]
pub trait LgoDelChildRepository {}

#[autumn_web::model(table = "lgo_del_parents")]
pub struct LgoDelParent {
    #[id]
    pub id: i64,
    pub name: String,
}

#[autumn_web::repository(
    LgoDelParent,
    table = "lgo_del_parents",
    dependent(PgLgoDelChildRepository, fk = "parent_id", on_delete = delete_all)
)]
pub trait LgoDelParentRepository {}

// ── nullify cascade into a ledgered child ────────────────────────────

#[autumn_web::model(table = "lgo_nul_children")]
pub struct LgoNulChild {
    #[id]
    pub id: i64,
    pub parent_id: Option<i64>,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(LgoNulChild, table = "lgo_nul_children", soft_delete, ledgered = true)]
pub trait LgoNulChildRepository {}

#[autumn_web::model(table = "lgo_nul_parents")]
pub struct LgoNulParent {
    #[id]
    pub id: i64,
    pub name: String,
}

#[autumn_web::repository(
    LgoNulParent,
    table = "lgo_nul_parents",
    dependent(PgLgoNulChildRepository, fk = "parent_id", on_delete = nullify)
)]
pub trait LgoNulParentRepository {}

// ── #[votable] on a ledgered target ──────────────────────────────────

#[autumn_web::model(table = "lgo_users")]
pub struct LgoUser {
    #[id]
    pub id: i64,
    pub name: String,
}

#[autumn_web::repository(LgoUser, table = "lgo_users")]
pub trait LgoUserRepository {}

#[autumn_web::model(table = "lgo_vote_posts")]
#[votable(
    by = LgoUser,
    aggregate = sum,
    table = lgo_post_votes,
    reactor_fk = voter_id,
    target_fk = post_id
)]
pub struct LgoVotePost {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub score: i64,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(LgoVotePost, table = "lgo_vote_posts", soft_delete, ledgered = true)]
pub trait LgoVotePostRepository {}

// ── #[commentable] into a ledgered comments table ────────────────────

#[autumn_web::model(table = "lgo_notes")]
#[commentable(by = LgoUser, table = lgo_note_comments)]
pub struct LgoNote {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub comment_count: i64,
}

#[autumn_web::repository(LgoNote, table = "lgo_notes")]
pub trait LgoNoteRepository {}

#[autumn_web::model(table = "lgo_note_comments")]
pub struct LgoNoteComment {
    #[id]
    pub id: i64,
    pub commentable_type: String,
    pub commentable_id: i64,
    pub parent_id: Option<i64>,
    pub author_id: i64,
    pub body: String,
    #[default]
    pub created_at: civil::DateTime,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(
    LgoNoteComment,
    table = "lgo_note_comments",
    soft_delete,
    ledgered = true
)]
pub trait LgoNoteCommentRepository {}

// ── #[votable] into a ledgered edge table ────────────────────────────

#[autumn_web::model(table = "lgo_like_posts")]
#[votable(
    by = LgoUser,
    aggregate = count,
    name = like,
    table = lgo_post_likes,
    reactor_fk = voter_id,
    target_fk = post_id
)]
pub struct LgoLikePost {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub like_count: i64,
}

#[autumn_web::repository(LgoLikePost, table = "lgo_like_posts")]
pub trait LgoLikePostRepository {}

/// The edge table, ledgered. Its own module: `#[votable]` declares a hidden
/// table of the same name.
mod likes {
    use autumn_web::time::civil;

    autumn_web::reexports::diesel::table! {
        lgo_post_likes (id) {
            id -> Int8,
            voter_id -> Int8,
            post_id -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }

    #[autumn_web::model(table = "lgo_post_likes")]
    pub struct LgoPostLike {
        #[id]
        pub id: i64,
        pub voter_id: i64,
        pub post_id: i64,
        #[default]
        pub deleted_at: Option<civil::DateTime>,
    }

    #[autumn_web::repository(LgoPostLike, table = "lgo_post_likes", soft_delete, ledgered = true)]
    pub trait LgoPostLikeRepository {}
}

// ── an unledgered repository on a ledgered table ─────────────────────

mod shadow {
    use super::schema::lgo_posts;
    use autumn_web::time::civil;

    #[autumn_web::model(table = "lgo_posts")]
    pub struct LgoShadowPost {
        #[id]
        pub id: i64,
        pub title: String,
        #[default]
        pub comment_count: i64,
        #[default]
        pub deleted_at: Option<civil::DateTime>,
    }

    #[autumn_web::repository(LgoShadowPost, table = "lgo_posts")]
    pub trait LgoShadowPostRepository {}
}

/// An unledgered repository on the ledgered `lgo_del_children`, named in a
/// `destroy` cascade.
mod shadow_children {
    use super::schema::lgo_del_children;
    use autumn_web::time::civil;

    #[autumn_web::model(table = "lgo_del_children")]
    pub struct LgoShadowChild {
        #[id]
        pub id: i64,
        pub parent_id: i64,
        #[default]
        pub deleted_at: Option<civil::DateTime>,
    }

    #[autumn_web::repository(LgoShadowChild, table = "lgo_del_children", soft_delete)]
    pub trait LgoShadowChildRepository {}
}

#[autumn_web::model(table = "lgo_shadow_parents")]
pub struct LgoShadowParent {
    #[id]
    pub id: i64,
    pub name: String,
}

#[autumn_web::repository(
    LgoShadowParent,
    table = "lgo_shadow_parents",
    dependent(
        shadow_children::PgLgoShadowChildRepository,
        fk = "parent_id",
        on_delete = destroy
    )
)]
pub trait LgoShadowParentRepository {}

// ── time columns written before the move to jiff ─────────────────────

#[autumn_web::model(table = "lgo_stamps")]
pub struct LgoStamp {
    #[id]
    pub id: i64,
    pub at: autumn_web::time::Timestamp,
    pub maybe_at: Option<autumn_web::time::Timestamp>,
    pub local: civil::DateTime,
    pub day: civil::Date,
    pub clock: civil::Time,
    pub maybe_clock: Option<civil::Time>,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(LgoStamp, table = "lgo_stamps", soft_delete, ledgered = true)]
pub trait LgoStampRepository {}

// ── harness ──────────────────────────────────────────────────────────

const LEDGER_UP: &str = include_str!(
    "../version_history_migrations_sqlite/20260826000000_create_ledger_revisions/up.sql"
);
const LEDGER_HIGH_WATER_UP: &str = include_str!(
    "../version_history_migrations_sqlite/20260901213107_create_ledger_high_water/up.sql"
);
const VERSION_HISTORY_UP: &str = include_str!(
    "../version_history_migrations_sqlite/20260526000000_create_version_history/up.sql"
);

async fn boot_pool(db_name: &str) -> SqlitePool {
    let config = DatabaseConfig {
        url: Some(format!("sqlite://file:{db_name}?mode=memory&cache=shared")),
        primary_pool_size: Some(1),
        ..Default::default()
    };
    let pool: SqlitePool = create_pool(&config)
        .expect("sqlite pool builds")
        .expect("a url is configured");
    let mut conn = pool.get().await.expect("checkout a connection");
    for ddl in [
        "CREATE TABLE lgo_posts (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, \
         comment_count BIGINT NOT NULL DEFAULT 0, deleted_at TIMESTAMP)",
        "CREATE TABLE lgo_comments (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         post_id BIGINT NOT NULL, body TEXT NOT NULL)",
        "CREATE TABLE lgo_plain_posts (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         title TEXT NOT NULL, comment_count BIGINT NOT NULL DEFAULT 0)",
        "CREATE TABLE lgo_plain_comments (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         post_id BIGINT NOT NULL)",
        "CREATE TABLE lgo_del_parents (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL)",
        "CREATE TABLE lgo_del_children (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         parent_id BIGINT NOT NULL, deleted_at TIMESTAMP)",
        "CREATE TABLE lgo_nul_parents (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL)",
        "CREATE TABLE lgo_nul_children (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         parent_id BIGINT, deleted_at TIMESTAMP)",
        "CREATE TABLE lgo_shadow_parents (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         name TEXT NOT NULL)",
        "CREATE TABLE lgo_users (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL)",
        "CREATE TABLE lgo_vote_posts (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         title TEXT NOT NULL, score BIGINT NOT NULL DEFAULT 0, deleted_at TIMESTAMP)",
        "CREATE TABLE lgo_post_votes (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         voter_id BIGINT NOT NULL, post_id BIGINT NOT NULL, \
         value SMALLINT NOT NULL CHECK (value IN (-1, 1)), UNIQUE (voter_id, post_id))",
        "CREATE TABLE lgo_like_posts (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         title TEXT NOT NULL, like_count BIGINT NOT NULL DEFAULT 0)",
        "CREATE TABLE lgo_post_likes (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         voter_id BIGINT NOT NULL, post_id BIGINT NOT NULL, deleted_at TIMESTAMP, \
         UNIQUE (voter_id, post_id))",
        "CREATE TABLE lgo_notes (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         title TEXT NOT NULL, comment_count BIGINT NOT NULL DEFAULT 0)",
        "CREATE TABLE lgo_note_comments (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         commentable_type TEXT NOT NULL, commentable_id BIGINT NOT NULL, \
         parent_id BIGINT, author_id BIGINT NOT NULL, body TEXT NOT NULL, \
         created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, deleted_at TIMESTAMP)",
        "CREATE TABLE lgo_stamps (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         at TEXT NOT NULL, maybe_at TEXT, local TEXT NOT NULL, day TEXT NOT NULL, \
         clock TEXT NOT NULL, maybe_clock TEXT, deleted_at TIMESTAMP)",
        VERSION_HISTORY_UP,
        LEDGER_UP,
        LEDGER_HIGH_WATER_UP,
    ] {
        conn.batch_execute(ddl)
            .await
            .unwrap_or_else(|err| panic!("apply DDL: {err}\n{ddl}"));
    }
    drop(conn);
    pool
}

fn out_of_band(err: &autumn_web::AutumnError) -> (&str, &str) {
    match err
        .downcast_chain_ref::<LedgerError>()
        .expect("the refusal is a typed LedgerError")
    {
        LedgerError::OutOfBandWrite { table, path } => (table, path),
        other => panic!("expected OutOfBandWrite, got {other:?}"),
    }
}

// ── tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_counter_cache_bump_on_a_ledgered_parent_is_refused() {
    let pool = boot_pool("lgo_counter").await;
    let posts = PgLgoPostRepository::with_pool_untracked(pool.clone());
    let comments = PgLgoCommentRepository::with_pool_untracked(pool);

    let post = posts
        .save(&NewLgoPost {
            title: "p".to_string(),
        })
        .await
        .expect("insert parent");

    let err = comments
        .save(&NewLgoComment {
            post_id: post.id,
            body: "c".to_string(),
        })
        .await
        .expect_err("a counter bump must not move a ledgered row unrecorded");
    let (table, path) = out_of_band(&err);
    assert_eq!(table, "lgo_posts");
    assert_eq!(path, "counter cache");

    let live = posts.find_by_id(post.id).await.unwrap().unwrap();
    assert_eq!(live.comment_count, 0, "the refused bump must not land");
    assert!(
        comments.find_all().await.expect("list").is_empty(),
        "the refused write rolls the child insert back"
    );
    let report = posts.ledger_verify(post.id).await.expect("verify");
    assert!(report.broken.is_none(), "no drift: {:?}", report.broken);
}

#[tokio::test]
async fn a_delete_all_cascade_into_a_ledgered_child_is_refused() {
    let pool = boot_pool("lgo_delete_all").await;
    let parents = PgLgoDelParentRepository::with_pool_untracked(pool.clone());
    let children = PgLgoDelChildRepository::with_pool_untracked(pool);

    let parent = parents
        .save(&NewLgoDelParent {
            name: "p".to_string(),
        })
        .await
        .expect("insert parent");
    let child = children
        .save(&NewLgoDelChild {
            parent_id: parent.id,
        })
        .await
        .expect("insert child");

    let err = parents
        .delete_by_id(parent.id)
        .await
        .expect_err("delete_all must not erase a ledgered row");
    let (table, path) = out_of_band(&err);
    assert_eq!(table, "lgo_del_children");
    assert_eq!(path, "dependent delete_all");

    assert!(children.find_by_id(child.id).await.unwrap().is_some());
    assert!(parents.find_by_id(parent.id).await.unwrap().is_some());
    let report = children.ledger_verify(child.id).await.expect("verify");
    assert!(report.broken.is_none(), "{:?}", report.broken);
}

#[tokio::test]
async fn a_nullify_cascade_into_a_ledgered_child_is_refused() {
    let pool = boot_pool("lgo_nullify").await;
    let parents = PgLgoNulParentRepository::with_pool_untracked(pool.clone());
    let children = PgLgoNulChildRepository::with_pool_untracked(pool);

    let parent = parents
        .save(&NewLgoNulParent {
            name: "p".to_string(),
        })
        .await
        .expect("insert parent");
    let child = children
        .save(&NewLgoNulChild {
            parent_id: Some(parent.id),
        })
        .await
        .expect("insert child");

    let err = parents
        .delete_by_id(parent.id)
        .await
        .expect_err("nullify must not change a ledgered row unrecorded");
    let (table, path) = out_of_band(&err);
    assert_eq!(table, "lgo_nul_children");
    assert_eq!(path, "dependent nullify");

    let live = children.find_by_id(child.id).await.unwrap().unwrap();
    assert_eq!(live.parent_id, Some(parent.id));
    let report = children.ledger_verify(child.id).await.expect("verify");
    assert!(report.broken.is_none(), "{:?}", report.broken);
}

/// The same paths keep working on tables that are not ledgered.
#[tokio::test]
async fn the_guard_does_not_touch_unledgered_tables() {
    assert!(!autumn_web::ledger::is_ledgered_table("lgo_plain_posts"));
    assert!(autumn_web::ledger::is_ledgered_table("lgo_posts"));

    let pool = boot_pool("lgo_plain").await;
    let posts = PgLgoPlainPostRepository::with_pool_untracked(pool.clone());
    let comments = PgLgoPlainCommentRepository::with_pool_untracked(pool);
    let post = posts
        .save(&NewLgoPlainPost {
            title: "p".to_string(),
        })
        .await
        .expect("insert parent");
    comments
        .save(&NewLgoPlainComment { post_id: post.id })
        .await
        .expect("an unledgered counter bump still works");
    let live = posts.find_by_id(post.id).await.unwrap().unwrap();
    assert_eq!(live.comment_count, 1);
}

// ── hand-written SQL: detected, not prevented ────────────────────────

/// Autumn cannot refuse SQL it does not issue. `ledger_verify` reports it.
#[tokio::test]
async fn a_hand_written_update_is_reported_as_live_state_mismatch() {
    use autumn_web::ledger::LedgerBreak;
    use diesel_async::RunQueryDsl as _;

    let pool = boot_pool("lgo_hand_update").await;
    let posts = PgLgoPostRepository::with_pool_untracked(pool.clone());
    let post = posts
        .save(&NewLgoPost {
            title: "p".to_string(),
        })
        .await
        .expect("insert");
    assert!(posts.ledger_verify(post.id).await.unwrap().is_intact());

    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query("UPDATE lgo_posts SET title = 'edited' WHERE id = ?")
        .bind::<diesel::sql_types::BigInt, _>(post.id)
        .execute(&mut *conn)
        .await
        .expect("hand-written update");
    drop(conn);

    let broken = posts
        .ledger_verify(post.id)
        .await
        .expect("verify")
        .broken
        .expect("a hand-written update must be reported");
    assert_eq!(broken.kind, LedgerBreak::LiveStateMismatch);
    assert_eq!(broken.seq, 1);
}

/// A hand-written `DELETE` is reported too.
#[tokio::test]
async fn a_hand_written_delete_is_reported_as_live_state_mismatch() {
    use autumn_web::ledger::LedgerBreak;
    use diesel_async::RunQueryDsl as _;

    let pool = boot_pool("lgo_hand_delete").await;
    let posts = PgLgoPostRepository::with_pool_untracked(pool.clone());
    let post = posts
        .save(&NewLgoPost {
            title: "p".to_string(),
        })
        .await
        .expect("insert");

    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query("DELETE FROM lgo_posts WHERE id = ?")
        .bind::<diesel::sql_types::BigInt, _>(post.id)
        .execute(&mut *conn)
        .await
        .expect("hand-written delete");
    drop(conn);

    let broken = posts
        .ledger_verify(post.id)
        .await
        .expect("verify")
        .broken
        .expect("a hand-written delete must be reported");
    assert_eq!(broken.kind, LedgerBreak::LiveStateMismatch);
}

/// The snapshot of a row whose time columns were `chrono` types when it was
/// written, as `chrono`'s serde wrote them: fractions in groups of 3, 6 or 9
/// digits, `Z` on the instant, no offset on the naive values.
fn chrono_era_stamp_snapshot(id: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "at": "2026-09-01T18:08:53.120Z",
        "maybe_at": "2026-09-01T18:08:53.000123Z",
        "local": "2026-09-01T18:08:53.123400",
        "day": "2026-09-01",
        "clock": "18:08:53.100",
        "maybe_clock": null,
        "deleted_at": null,
    })
}

/// A ledgered row whose time columns moved from `chrono` to `jiff` with no
/// other change still verifies against a head written in `chrono`'s encoding.
/// `jiff`'s own serde trims a fraction to its shortest form (`.12`), so the
/// durable codec must keep `chrono`'s digits for the two to compare equal.
#[tokio::test]
async fn a_head_written_with_chrono_time_text_verifies_against_the_jiff_row() {
    use diesel_async::RunQueryDsl as _;

    let pool = boot_pool("lgo_chrono_era").await;
    let stamps = PgLgoStampRepository::with_pool_untracked(pool.clone());
    let at = "2026-09-01T18:08:53.12Z"
        .parse::<autumn_web::time::Timestamp>()
        .unwrap();
    let stamp = stamps
        .save(&NewLgoStamp {
            at,
            maybe_at: Some(
                "2026-09-01T18:08:53.000123Z"
                    .parse::<autumn_web::time::Timestamp>()
                    .unwrap(),
            ),
            local: civil::date(2026, 9, 1).at(18, 8, 53, 123_400_000),
            day: civil::date(2026, 9, 1),
            clock: civil::time(18, 8, 53, 100_000_000),
            maybe_clock: None,
        })
        .await
        .expect("insert");
    assert_eq!(stamp.at, at, "the column keeps the fraction");

    let chrono_era = chrono_era_stamp_snapshot(stamp.id);
    assert_eq!(
        stamp.__autumn_commit_hook_to_value().expect("encode"),
        chrono_era,
        "the durable codec writes chrono's time text"
    );
    let decoded = LgoStamp::__autumn_commit_hook_from_value(chrono_era.clone()).expect("decode");
    assert_eq!(
        (
            decoded.at,
            decoded.maybe_at,
            decoded.local,
            decoded.day,
            decoded.clock,
            decoded.maybe_clock,
        ),
        (
            stamp.at,
            stamp.maybe_at,
            stamp.local,
            stamp.day,
            stamp.clock,
            stamp.maybe_clock,
        ),
        "chrono's time text decodes to the same row"
    );

    let mut revisions = stamps.ledger_revisions(stamp.id).await.expect("revisions");
    let head = revisions.pop().expect("the insert wrote a revision");
    assert_eq!(
        head.snapshot, chrono_era,
        "the stored snapshot is chrono's text"
    );
    assert!(stamps.ledger_verify(stamp.id).await.unwrap().is_intact());

    // Rewrite the head as a chain written before the move would hold it:
    // chrono's snapshot bytes, hashed the way the framework hashes them.
    // Re-deriving the current hash first proves the inputs are complete.
    let rehash = |snapshot: &serde_json::Value| {
        autumn_web::ledger::revision_hash(&autumn_web::ledger::RevisionHashInput {
            prev_hash: head.prev_hash.as_deref(),
            table_name: "lgo_stamps",
            tenant_id: head
                .tenant_id
                .as_ref()
                .map(autumn_web::tenancy::TenantId::as_str),
            record_id: stamp.id,
            seq: head.seq,
            op: head.op,
            actor: &head.actor,
            request_id: head.request_id.as_deref(),
            snapshot,
            valid_from: head.valid_from,
            recorded_at: head.recorded_at,
        })
    };
    assert_eq!(rehash(&head.snapshot), head.hash);
    let chrono_hash = rehash(&chrono_era);
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query("UPDATE _autumn_ledger_revisions SET snapshot = ?, hash = ? WHERE id = ?")
        .bind::<diesel::sql_types::Text, _>(autumn_web::ledger::canonical_json(&chrono_era))
        .bind::<diesel::sql_types::Text, _>(chrono_hash.clone())
        .bind::<diesel::sql_types::BigInt, _>(head.id)
        .execute(&mut *conn)
        .await
        .expect("rewrite the head");
    diesel::sql_query(
        "UPDATE _autumn_ledger_high_water SET head_hash = ? \
         WHERE table_name = 'lgo_stamps' AND record_id = ?",
    )
    .bind::<diesel::sql_types::Text, _>(chrono_hash)
    .bind::<diesel::sql_types::BigInt, _>(stamp.id)
    .execute(&mut *conn)
    .await
    .expect("move the mark to the rewritten head");
    drop(conn);

    let report = stamps.ledger_verify(stamp.id).await.expect("verify");
    assert!(
        report.broken.is_none(),
        "an unchanged row must not be reported: {:?}",
        report.broken
    );
}

/// Zero false positives: repository writes and refused paths leave the
/// chain intact.
#[tokio::test]
async fn refused_paths_and_repository_writes_never_report_a_mismatch() {
    use autumn_web::hooks::Patch;

    let pool = boot_pool("lgo_no_false_positive").await;
    let posts = PgLgoPostRepository::with_pool_untracked(pool.clone());
    let comments = PgLgoCommentRepository::with_pool_untracked(pool);
    let post = posts
        .save(&NewLgoPost {
            title: "p".to_string(),
        })
        .await
        .expect("insert");
    for step in 0..3 {
        posts
            .update(
                post.id,
                &UpdateLgoPost {
                    title: Patch::Set(format!("p{step}")),
                },
            )
            .await
            .expect("update");
        // Refused every time. The chain must stay true.
        let err = comments
            .save(&NewLgoComment {
                post_id: post.id,
                body: "c".to_string(),
            })
            .await
            .expect_err("refused");
        assert_eq!(out_of_band(&err), ("lgo_posts", "counter cache"));
    }
    posts.delete_by_id(post.id).await.expect("soft delete");
    posts.restore(post.id).await.expect("restore");

    let report = posts.ledger_verify(post.id).await.expect("verify");
    assert!(report.is_intact(), "{report:?}");
    assert_eq!(report.revisions_checked, 6);
}

// ── #2319 audit: more framework paths ────────────────────────────────

/// `react()` updates the target's aggregate column with raw SQL.
#[tokio::test]
async fn a_reaction_on_a_ledgered_target_is_refused() {
    let pool = boot_pool("lgo_votable").await;
    let users = PgLgoUserRepository::with_pool_untracked(pool.clone());
    let posts = PgLgoVotePostRepository::with_pool_untracked(pool);
    let user = users
        .save(&NewLgoUser {
            name: "ada".to_string(),
        })
        .await
        .expect("user");
    let post = posts
        .save(&NewLgoVotePost {
            title: "p".to_string(),
        })
        .await
        .expect("post");

    let err = posts
        .react(user.id, post.id, 1)
        .await
        .expect_err("a reaction must not move a ledgered row unrecorded");
    assert_eq!(out_of_band(&err), ("lgo_vote_posts", "votable aggregate"));
    let live = posts.find_by_id(post.id).await.unwrap().unwrap();
    assert_eq!(live.score, 0);
    assert!(posts.ledger_verify(post.id).await.unwrap().is_intact());
}

/// `react()` writes the edge table with raw SQL, too.
#[tokio::test]
async fn a_reaction_into_a_ledgered_edge_table_is_refused() {
    use likes::{LgoPostLikeRepository as _, PgLgoPostLikeRepository};

    let pool = boot_pool("lgo_votable_edge").await;
    let users = PgLgoUserRepository::with_pool_untracked(pool.clone());
    let posts = PgLgoLikePostRepository::with_pool_untracked(pool.clone());
    let likes = PgLgoPostLikeRepository::with_pool_untracked(pool);
    let user = users
        .save(&NewLgoUser {
            name: "ada".to_string(),
        })
        .await
        .expect("user");
    let post = posts
        .save(&NewLgoLikePost {
            title: "p".to_string(),
        })
        .await
        .expect("post");

    let err = posts
        .react(user.id, post.id)
        .await
        .expect_err("a reaction must not write a ledgered edge table");
    assert_eq!(out_of_band(&err), ("lgo_post_likes", "votable edge"));
    assert!(likes.find_all().await.expect("list").is_empty());
    let live = posts.find_by_id(post.id).await.unwrap().unwrap();
    assert_eq!(live.like_count, 0);
}

/// `add_comment` / `delete_comment` write the comments table with raw SQL.
#[tokio::test]
async fn a_comment_write_into_a_ledgered_comments_table_is_refused() {
    let pool = boot_pool("lgo_commentable").await;
    let users = PgLgoUserRepository::with_pool_untracked(pool.clone());
    let notes = PgLgoNoteRepository::with_pool_untracked(pool.clone());
    let comments = PgLgoNoteCommentRepository::with_pool_untracked(pool);
    let user = users
        .save(&NewLgoUser {
            name: "ada".to_string(),
        })
        .await
        .expect("user");
    let note = notes
        .save(&NewLgoNote {
            title: "n".to_string(),
        })
        .await
        .expect("note");

    let err = notes
        .add_comment(note.id, user.id, "hi", None)
        .await
        .expect_err("add refused");
    assert_eq!(out_of_band(&err), ("lgo_note_comments", "commentable"));
    let err = notes
        .delete_comment(note.id, 1)
        .await
        .expect_err("delete refused");
    assert_eq!(out_of_band(&err), ("lgo_note_comments", "commentable"));
    assert!(comments.find_all().await.expect("list").is_empty());
}

/// A repository that is not ledgered cannot write to a ledgered table.
/// It can still read it.
#[tokio::test]
async fn an_unledgered_repository_cannot_write_to_a_ledgered_table() {
    use shadow::{LgoShadowPostRepository as _, NewLgoShadowPost, PgLgoShadowPostRepository};

    let pool = boot_pool("lgo_shadow").await;
    let posts = PgLgoPostRepository::with_pool_untracked(pool.clone());
    let shadow = PgLgoShadowPostRepository::with_pool_untracked(pool);
    let post = posts
        .save(&NewLgoPost {
            title: "p".to_string(),
        })
        .await
        .expect("insert");

    let err = shadow
        .save(&NewLgoShadowPost {
            title: "q".to_string(),
        })
        .await
        .expect_err("an unledgered write must be refused");
    assert_eq!(
        out_of_band(&err),
        ("lgo_posts", "a repository that is not ledgered")
    );
    let err = shadow
        .delete_by_id(post.id)
        .await
        .expect_err("an unledgered delete must be refused");
    assert_eq!(
        out_of_band(&err),
        ("lgo_posts", "a repository that is not ledgered")
    );

    assert_eq!(
        shadow.find_by_id(post.id).await.unwrap().unwrap().title,
        "p"
    );
    assert!(posts.ledger_verify(post.id).await.unwrap().is_intact());
}

/// A model factory inserts with raw diesel and records no revision.
#[tokio::test]
#[should_panic(expected = "factory cannot write to ledgered table lgo_posts")]
async fn a_factory_insert_into_a_ledgered_table_is_refused() {
    let pool = boot_pool("lgo_factory").await;
    let _ = LgoPost::factory().title("p").create(&pool).await;
}

/// A `destroy` cascade through an unledgered repository of a ledgered table
/// runs on the parent's connection. It is refused too.
#[tokio::test]
async fn a_destroy_cascade_through_an_unledgered_repository_is_refused() {
    let pool = boot_pool("lgo_shadow_destroy").await;
    let parents = PgLgoShadowParentRepository::with_pool_untracked(pool.clone());
    let children = PgLgoDelChildRepository::with_pool_untracked(pool);
    let parent = parents
        .save(&NewLgoShadowParent {
            name: "p".to_string(),
        })
        .await
        .expect("parent");
    let child = children
        .save(&NewLgoDelChild {
            parent_id: parent.id,
        })
        .await
        .expect("child");

    let err = parents
        .delete_by_id(parent.id)
        .await
        .expect_err("the cascade must not soft-delete a ledgered row unrecorded");
    assert_eq!(
        out_of_band(&err),
        ("lgo_del_children", "a repository that is not ledgered")
    );
    let live = children.find_by_id(child.id).await.unwrap().unwrap();
    assert!(live.deleted_at.is_none());
    assert!(children.ledger_verify(child.id).await.unwrap().is_intact());
}
