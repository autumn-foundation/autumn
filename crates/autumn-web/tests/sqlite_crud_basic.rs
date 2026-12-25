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
