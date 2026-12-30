//! Basic `#[repository]` CRUD proof on the `SQLite` runtime backend (issue
//! #1996, wave B+C).
//!
//! The scope-threading proof (`sqlite_scoped_repository.rs`) deliberately does
//! **not** instantiate a full `#[repository]`, because the default CRUD the
//! macro generates — pessimistic `FOR UPDATE` locking, an `ON CONFLICT … DO
//! UPDATE` upsert set-clause bounded to `QueryFragment<Pg>`, and a Postgres
//! multi-row batch insert (`BatchInsert<…, false>` / the `DEFAULT` keyword) —
//! used Postgres-only diesel query fragments that could not compile against the
//! `SQLite` backend at all.
//!
//! This test pins that those always-emitted constructs are now backend-portable:
//! it declares a **simple** model + repository (unscoped, unversioned, not
//! searchable, no hooks), boots an in-memory `SQLite` pool through the real
//! [`autumn_web::db::create_pool`] path, and exercises the generated CRUD end to
//! end — `save` (single-row insert + `RETURNING`), `find_by_id`, `update`
//! (read-modify-write, i.e. the `FOR UPDATE` → `maybe_for_update!` seam),
//! `count`, `save_many` (the cfg-dual batch-insert path), and `delete_by_id`.
//! Running to green means the whole generated CRUD surface type-checked **and**
//! executed on `SQLite` with no Docker.
//!
//! Only meaningful under `--features sqlite`; the file is
//! `#![cfg(feature = "sqlite")]` so a default `cargo test` compiles it to an
//! empty (passing) binary. Run explicitly:
//! `cargo test -p autumn-web --features sqlite --test sqlite_crud_basic`.
#![cfg(feature = "sqlite")]
#![allow(
    clippy::float_cmp,
    reason = "the generated code of `CrudScore` compares its `f32` field"
)]

use autumn_web::config::DatabaseConfig;
use autumn_web::db::{RuntimeConnection, create_pool};
use autumn_web::reexports::{diesel, diesel_async};

use diesel_async::RunQueryDsl as _;
use diesel_async::pooled_connection::deadpool::Pool;

type SqlitePool = Pool<RuntimeConnection>;

mod schema {
    autumn_web::reexports::diesel::table! {
        crud_notes (id) {
            id -> Int8,
            content -> Text,
            views -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        crud_events (id) {
            id -> Int8,
            seen_at -> Timestamp,
        }
    }
}

use schema::{crud_events, crud_notes};

#[autumn_web::model]
pub struct CrudNote {
    #[id]
    pub id: i64,
    pub content: String,
    pub views: i64,
}

#[autumn_web::repository(CrudNote)]
pub trait CrudNoteRepository {}

#[autumn_web::model]
pub struct CrudEvent {
    #[id]
    pub id: i64,
    pub seen_at: autumn_web::time::civil::DateTime,
}

#[autumn_web::repository(
    CrudEvent,
    cursor_key = seen_at,
    cursor_key_type = autumn_web::time::civil::DateTime
)]
pub trait CrudEventRepository {}

async fn boot_pool(database: &str, table: &str) -> SqlitePool {
    // A shared-cache in-memory database so every pooled checkout observes the
    // same schema (a bare `:memory:` target is private per connection). The
    // pool's per-connection setup already turns on `foreign_keys`/`busy_timeout`.
    let config = DatabaseConfig {
        url: Some(format!("sqlite://file:{database}?mode=memory&cache=shared")),
        primary_pool_size: Some(1),
        ..Default::default()
    };
    let pool: SqlitePool = create_pool(&config)
        .expect("sqlite pool builds via build_sqlite_pool")
        .expect("a url is configured");

    {
        let mut conn = pool.get().await.expect("checkout a sqlite connection");
        diesel::sql_query(table)
            .execute(&mut *conn)
            .await
            .expect("create the table");
    }

    pool
}

#[tokio::test]
async fn generated_crud_compiles_and_runs_on_sqlite() {
    let pool = boot_pool(
        "crud_basic",
        "CREATE TABLE crud_notes (\
             id INTEGER PRIMARY KEY AUTOINCREMENT, \
             content TEXT NOT NULL, \
             views BIGINT NOT NULL DEFAULT 0\
         )",
    )
    .await;
    let repo = PgCrudNoteRepository::with_pool_untracked(pool);

    // insert (single-row) + RETURNING
    let created = repo
        .save(&NewCrudNote {
            content: "first".to_string(),
            views: 0,
        })
        .await
        .expect("save inserts a row and returns it");
    assert_eq!(created.content, "first");
    assert!(created.id > 0, "autoincrement id assigned");

    // find_by_id round-trips the inserted row
    let found = repo
        .find_by_id(created.id)
        .await
        .expect("find_by_id query")
        .expect("row exists");
    assert_eq!(found.content, "first");
    assert_eq!(found.views, 0);

    // update — the read-modify-write path (the FOR UPDATE → maybe_for_update! seam)
    let updated = repo
        .update(
            created.id,
            &UpdateCrudNote {
                content: autumn_web::hooks::Patch::Set("first-edited".to_string()),
                views: autumn_web::hooks::Patch::Set(7),
            },
        )
        .await
        .expect("update mutates and returns the row");
    assert_eq!(updated.content, "first-edited");
    assert_eq!(updated.views, 7);

    // save_many — the cfg-dual batch-insert path (2 rows)
    let many = repo
        .save_many(&[
            NewCrudNote {
                content: "second".to_string(),
                views: 1,
            },
            NewCrudNote {
                content: "third".to_string(),
                views: 2,
            },
        ])
        .await
        .expect("save_many inserts a batch and returns the rows");
    assert_eq!(many.len(), 2);
    let mut contents: Vec<&str> = many.iter().map(|m| m.content.as_str()).collect();
    contents.sort_unstable();
    assert_eq!(contents, ["second", "third"]);

    // count — 3 rows total (1 from save + 2 from save_many)
    let total = repo.count().await.expect("count query");
    assert_eq!(total, 3);

    // The scoped query builder: typed filter, order, offset, limit and first.
    {
        use autumn_web::reexports::diesel::prelude::*;
        // `views > 1` ties "first-edited" and "third". The id breaks the tie.
        let busy = repo
            .query()
            .filter(CrudNote::views.gt(0))
            .order(CrudNote::views.gt(1).desc())
            .then_order_by(CrudNote::id.desc())
            .load()
            .await
            .expect("scoped query loads on sqlite");
        let busy: Vec<&str> = busy.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(busy, ["third", "first-edited", "second"]);
        let page = repo
            .query()
            .order(CrudNote::views.gt(1).desc())
            .then_order_by(CrudNote::id.desc())
            .offset(1)
            .limit(1)
            .load()
            .await
            .expect("scoped page loads on sqlite");
        let page: Vec<&str> = page.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(page, ["first-edited"]);
        let least = repo
            .query()
            .order(CrudNote::views.asc())
            .first()
            .await
            .expect("scoped first on sqlite")
            .expect("a row");
        assert_eq!(least.content, "second");
    }

    // delete_by_id removes one row
    repo.delete_by_id(created.id)
        .await
        .expect("delete_by_id removes the row");
    assert!(
        repo.find_by_id(created.id)
            .await
            .expect("find_by_id after delete")
            .is_none(),
        "deleted row is gone"
    );
    assert_eq!(repo.count().await.expect("count after delete"), 2);
}

mod position_schema {
    autumn_web::reexports::diesel::table! {
        position_items (id) {
            id -> Int8,
            list_id -> Int8,
            rank -> Int8,
        }
    }
}

use position_schema::position_items;

#[autumn_web::model]
pub struct PositionItem {
    #[id]
    pub id: i64,
    pub list_id: i64,
    #[position]
    pub rank: i64,
}

#[autumn_web::repository(PositionItem, position(column = "rank", scope = "list_id"))]
pub trait PositionItemRepository {}

/// The `position(...)` move methods run on `SQLite`: each keeps its list
/// contiguous and leaves the other list alone.
#[tokio::test]
async fn sqlite_position_moves() {
    use diesel::{ExpressionMethods as _, QueryDsl as _};

    let config = DatabaseConfig {
        url: Some("sqlite://file:position_moves?mode=memory&cache=shared".to_string()),
        primary_pool_size: Some(1),
        ..Default::default()
    };
    let pool: SqlitePool = create_pool(&config).expect("pool").expect("a url is set");
    let mut conn = pool.get().await.expect("checkout");
    for sql in [
        "CREATE TABLE position_items (id INTEGER PRIMARY KEY, list_id BIGINT NOT NULL, \
         rank BIGINT NOT NULL DEFAULT 0)",
        "INSERT INTO position_items VALUES (1, 1, 0), (2, 1, 1), (3, 1, 2), (4, 1, 3), (5, 2, 0)",
    ] {
        diesel::sql_query(sql).execute(&mut *conn).await.expect(sql);
    }
    drop(conn);
    let repo = PgPositionItemRepository::with_pool_untracked(pool.clone());
    let order = async || -> Vec<i64> {
        let mut conn = pool.get().await.expect("checkout");
        position_items::table
            .filter(position_items::list_id.eq(1))
            .order(position_items::rank.asc())
            .select(position_items::id)
            .load(&mut *conn)
            .await
            .expect("order")
    };

    repo.move_to(1, 99).await.expect("move_to clamps");
    assert_eq!(order().await, vec![2, 3, 4, 1]);
    repo.move_up(1).await.expect("move_up");
    assert_eq!(order().await, vec![2, 3, 1, 4]);
    repo.move_down(2).await.expect("move_down");
    assert_eq!(order().await, vec![3, 2, 1, 4]);
    repo.move_before(4, 3).await.expect("move_before");
    assert_eq!(order().await, vec![4, 3, 2, 1]);
    repo.move_after(4, 2).await.expect("move_after");
    assert_eq!(order().await, vec![3, 2, 4, 1]);
    assert!(repo.move_before(1, 5).await.is_err(), "another list");
    assert!(repo.move_up(77).await.is_err(), "no such row");
    assert_eq!(order().await, vec![3, 2, 4, 1]);
}

/// Pages of two over timestamps that tie, so a page ends inside a tie.
#[tokio::test]
async fn cursor_page_walks_ties_on_sqlite() {
    use autumn_web::pagination::CursorRequest;
    use autumn_web::time::civil::date;

    let pool = boot_pool(
        "crud_cursor",
        "CREATE TABLE crud_events (\
             id INTEGER PRIMARY KEY AUTOINCREMENT, seen_at TIMESTAMP NOT NULL)",
    )
    .await;
    let repo = PgCrudEventRepository::with_pool_untracked(pool);
    // Ids 1 to 7. Ids 2, 3, 5 and 6 share the day in the middle.
    for day in [1, 2, 2, 3, 2, 2, 1] {
        let seen_at = date(2026, 1, day).at(9, 30, 0, 0);
        repo.save(&NewCrudEvent { seen_at }).await.expect("save");
    }

    let mut pages = Vec::new();
    let mut cursor = None;
    loop {
        let page = repo
            .cursor_page(&CursorRequest::new(cursor, 2))
            .await
            .expect("cursor_page on sqlite");
        pages.push(page.content.iter().map(|e| e.id).collect::<Vec<_>>());
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, [vec![4, 6], vec![5, 3], vec![2, 7], vec![1]]);
}

mod stored_key_schema {
    autumn_web::reexports::diesel::table! {
        crud_stamps (id) {
            id -> Int8,
            title -> Text,
            created_at -> TimestamptzSqlite,
        }
    }
    autumn_web::reexports::diesel::table! {
        crud_scores (id) {
            id -> Int8,
            score -> Float4,
        }
    }
    autumn_web::reexports::diesel::table! {
        crud_ranks (id) {
            id -> Int8,
            rank -> Int4,
        }
    }
}
use stored_key_schema::{crud_ranks, crud_scores, crud_stamps};

#[autumn_web::model]
pub struct CrudStamp {
    #[id]
    pub id: i64,
    pub title: String,
    #[default]
    pub created_at: autumn_web::time::Timestamp,
}

#[autumn_web::repository(
    CrudStamp,
    cursor_key = created_at,
    cursor_key_type = autumn_web::time::Timestamp
)]
pub trait CrudStampRepository {}

#[autumn_web::model]
pub struct CrudScore {
    #[id]
    pub id: i64,
    pub score: f32,
}

#[autumn_web::repository(CrudScore, cursor_key = score, cursor_key_type = f32)]
pub trait CrudScoreRepository {}

#[autumn_web::model]
pub struct CrudRank {
    #[id]
    pub id: i64,
    pub rank: i32,
}

#[autumn_web::repository(CrudRank, cursor_key = rank, cursor_key_type = i32)]
pub trait CrudRankRepository {}

/// What `autumn schema diff --backend sqlite` writes for [`CrudStamp`].
const CRUD_STAMPS: &str = "CREATE TABLE crud_stamps (\
     id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, \
     created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)";

async fn execute(pool: &SqlitePool, sql: &str) {
    let mut conn = pool.get().await.expect("checkout");
    diesel::sql_query(sql)
        .execute(&mut conn)
        .await
        .expect("statement runs");
}

/// The ids of each page, from the first page to the last.
async fn walk_stamps(repo: &PgCrudStampRepository, size: u32) -> Vec<Vec<i64>> {
    use autumn_web::pagination::CursorRequest;
    let mut pages = Vec::new();
    let mut cursor = None;
    loop {
        let page = repo
            .cursor_page(&CursorRequest::new(cursor, size))
            .await
            .expect("cursor_page");
        pages.push(page.content.iter().map(|row| row.id).collect());
        cursor = page.next_cursor;
        assert!(pages.len() <= 20, "the feed never ends: {pages:?}");
        if cursor.is_none() {
            return pages;
        }
    }
}

/// `CURRENT_TIMESTAMP` stores no offset, and a bound `Timestamp` has one. The
/// two are different text for one instant (#4246).
#[tokio::test]
async fn cursor_page_does_not_repeat_rows_the_database_stamped() {
    let pool = boot_pool("crud_stamps_default", CRUD_STAMPS).await;
    let repo = PgCrudStampRepository::with_pool_untracked(pool.clone());
    for title in ["a", "b", "c", "d", "e"] {
        let title = title.into();
        repo.save(&NewCrudStamp { title }).await.expect("save");
    }
    // One second for all the rows, so the test does not depend on the clock.
    execute(
        &pool,
        "UPDATE crud_stamps SET created_at = '2026-12-27 07:14:49'",
    )
    .await;
    assert_eq!(
        walk_stamps(&repo, 2).await,
        [vec![5, 4], vec![3, 2], vec![1]]
    );
    assert_eq!(walk_stamps(&repo, 1).await.concat(), [5, 4, 3, 2, 1]);
}

/// One table can hold a layout for each writer: the default, the app, an
/// import. Each row comes back once, in the order the database gives them.
#[tokio::test]
async fn cursor_page_returns_each_row_once_over_mixed_layouts() {
    let pool = boot_pool("crud_stamps_mixed", CRUD_STAMPS).await;
    execute(
        &pool,
        "INSERT INTO crud_stamps (title, created_at) VALUES \
         ('default', '2026-12-27 07:14:49'), \
         ('app', '2026-12-27 07:14:49+00:00'), \
         ('default', '2026-12-27 07:14:49'), \
         ('app', '2026-12-27 07:14:49.500000+00:00'), \
         ('import', '2026-12-27T07:14:49Z'), \
         ('later', '2026-12-28 00:00:00')",
    )
    .await;
    let repo = PgCrudStampRepository::with_pool_untracked(pool);
    for size in [1, 2, 3, 7] {
        assert_eq!(
            walk_stamps(&repo, size).await.concat(),
            [6, 5, 4, 2, 3, 1],
            "page size {size}"
        );
    }
}

/// A client can hold a cursor from before the upgrade. It carries the key and
/// the id, and not the stored value.
#[tokio::test]
async fn cursor_page_reads_a_cursor_of_an_older_release() {
    use autumn_web::pagination::{Cursor, CursorRequest};
    let pool = boot_pool("crud_stamps_old_cursor", CRUD_STAMPS).await;
    execute(
        &pool,
        "INSERT INTO crud_stamps (title, created_at) VALUES \
         ('a', '2026-12-27 07:14:49+00:00'), \
         ('b', '2026-12-27 07:14:49+00:00'), \
         ('c', '2026-12-27 07:14:49+00:00')",
    )
    .await;
    let repo = PgCrudStampRepository::with_pool_untracked(pool);
    let key: autumn_web::time::Timestamp = "2026-12-27T07:14:49Z".parse().expect("timestamp");
    let token = Cursor::encode(&(key, 2_i64)).expect("encode");
    let page = repo
        .cursor_page(&CursorRequest::new(Some(token), 5))
        .await
        .expect("cursor_page");
    assert_eq!(page.content.iter().map(|r| r.id).collect::<Vec<_>>(), [1]);
}

/// Raw SQL stores `0.1` as an `f64`. The model reads it as an `f32`, which is
/// a different number.
#[tokio::test]
async fn cursor_page_does_not_repeat_a_rounded_float() {
    use autumn_web::pagination::CursorRequest;
    let pool = boot_pool(
        "crud_scores",
        "CREATE TABLE crud_scores (\
             id INTEGER PRIMARY KEY AUTOINCREMENT, score REAL NOT NULL)",
    )
    .await;
    execute(
        &pool,
        "INSERT INTO crud_scores (score) VALUES (0.1), (0.1), (0.7), (0.7)",
    )
    .await;
    let repo = PgCrudScoreRepository::with_pool_untracked(pool);
    let mut ids = Vec::new();
    let mut cursor = None;
    for _ in 0..10 {
        let page = repo
            .cursor_page(&CursorRequest::new(cursor, 1))
            .await
            .expect("cursor_page");
        ids.extend(page.content.iter().map(|row| row.id));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(ids, [4, 3, 2, 1]);
}

/// A 32-bit key and a julian day in a timestamp column. `SQLite` stores both
/// as a number that is not of the declared type.
#[tokio::test]
async fn cursor_page_binds_a_key_by_its_stored_type() {
    use autumn_web::pagination::CursorRequest;
    let pool = boot_pool(
        "crud_ranks",
        "CREATE TABLE crud_ranks (\
             id INTEGER PRIMARY KEY AUTOINCREMENT, rank INTEGER NOT NULL)",
    )
    .await;
    execute(&pool, "INSERT INTO crud_ranks (rank) VALUES (1), (2), (2)").await;
    let repo = PgCrudRankRepository::with_pool_untracked(pool);
    let first = repo
        .cursor_page(&CursorRequest::new(None, 1))
        .await
        .expect("page 1");
    let rest = repo
        .cursor_page(&CursorRequest::new(first.next_cursor, 5))
        .await
        .expect("page 2");
    assert_eq!(first.content[0].id, 3);
    assert_eq!(
        rest.content.iter().map(|r| r.id).collect::<Vec<_>>(),
        [2, 1]
    );

    let pool = boot_pool(
        "crud_stamps_julian",
        "CREATE TABLE crud_stamps (\
             id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, \
             created_at TIMESTAMP NOT NULL)",
    )
    .await;
    execute(
        &pool,
        "INSERT INTO crud_stamps (title, created_at) VALUES \
         ('a', 2461401.8019), ('b', 2461401.8019), ('c', 2461402.5)",
    )
    .await;
    let repo = PgCrudStampRepository::with_pool_untracked(pool);
    assert_eq!(walk_stamps(&repo, 1).await.concat(), [3, 2, 1]);
}

const CRUD_NOTES_DDL: &str = "CREATE TABLE crud_notes (\
     id INTEGER PRIMARY KEY AUTOINCREMENT, \
     content TEXT NOT NULL, \
     views BIGINT NOT NULL DEFAULT 0\
 )";

/// Issue #4301: an update that sets no column returns the stored row.
#[tokio::test]
async fn an_update_with_no_fields_returns_the_row() {
    let pool = boot_pool("crud_empty_update", CRUD_NOTES_DDL).await;
    let repo = PgCrudNoteRepository::with_pool_untracked(pool);
    let created = repo
        .save(&NewCrudNote {
            content: "x".to_string(),
            views: 3,
        })
        .await
        .expect("save");

    let updated = repo
        .update(created.id, &UpdateCrudNote::default())
        .await
        .expect("an update with no fields is not an error");

    assert_eq!(updated.id, created.id);
    assert_eq!(updated.content, "x");
    assert_eq!(updated.views, 3);
}

/// Issue #4301: a missing row is a 404, with fields in the update or without.
#[tokio::test]
async fn an_update_of_a_missing_row_is_a_404() {
    let pool = boot_pool("crud_missing_update", CRUD_NOTES_DDL).await;
    let repo = PgCrudNoteRepository::with_pool_untracked(pool);
    let with_a_field = UpdateCrudNote {
        content: autumn_web::hooks::Patch::Set("y".to_string()),
        ..Default::default()
    };

    for changes in [UpdateCrudNote::default(), with_a_field] {
        let error = repo
            .update(77, &changes)
            .await
            .expect_err("there is no row 77");
        assert_eq!(error.status().as_u16(), 404, "{error}");
    }
}

/// Issue #4301: `update_many` with no fields returns the rows that exist, once
/// each.
#[tokio::test]
async fn an_update_many_with_no_fields_returns_the_rows() {
    let pool = boot_pool("crud_empty_update_many", CRUD_NOTES_DDL).await;
    let repo = PgCrudNoteRepository::with_pool_untracked(pool);
    let mut ids = Vec::new();
    for content in ["a", "b"] {
        let note = NewCrudNote {
            content: content.to_string(),
            views: 0,
        };
        ids.push(repo.save(&note).await.expect("save").id);
    }

    let updated = repo
        .update_many(&[ids[1], ids[0], ids[1], 77], &UpdateCrudNote::default())
        .await
        .expect("an update_many with no fields is not an error");

    let rows: Vec<_> = updated.iter().map(|n| (n.id, n.content.as_str())).collect();
    assert_eq!(rows, [(ids[0], "a"), (ids[1], "b")]);
}
