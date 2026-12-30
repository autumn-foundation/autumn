//! A `#[model]` may declare `tenant_id: TenantId` (ADR 0057, stage 3b).
//!
//! The generated model and `tenant_scoped` repository code must accept the
//! typed field as well as a `String` one, and keep each tenant's rows apart.
//! This runs the CRUD and bulk surface on `SQLite` with no Docker.
//!
//! Run: `cargo test -p autumn-web --features sqlite --test sqlite_typed_tenant_id`.
#![cfg(feature = "sqlite")]

use autumn_web::config::DatabaseConfig;
use autumn_web::db::{RuntimeConnection, create_pool};
use autumn_web::hooks::Patch;
use autumn_web::reexports::{diesel, diesel_async};
use autumn_web::tenancy::{TenantId, with_tenant};

use diesel_async::RunQueryDsl as _;
use diesel_async::pooled_connection::deadpool::Pool;

type SqlitePool = Pool<RuntimeConnection>;

mod schema {
    autumn_web::reexports::diesel::table! {
        typed_notes (id) {
            id -> Int8,
            content -> Text,
            tenant_id -> Text,
        }
    }

    autumn_web::reexports::diesel::table! {
        typed_lock_notes (id) {
            id -> Int8,
            content -> Text,
            tenant_id -> Text,
            lock_version -> Int8,
        }
    }

    autumn_web::reexports::diesel::table! {
        typed_search_notes (id) {
            id -> Int8,
            title -> Text,
            tenant_id -> Text,
        }
    }
}

use schema::{typed_lock_notes, typed_notes, typed_search_notes};

#[autumn_web::model(table = "typed_search_notes")]
#[searchable(language = "english")]
pub struct TypedSearchNote {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
    #[default]
    pub tenant_id: TenantId,
}

#[autumn_web::repository(
    TypedSearchNote,
    table = "typed_search_notes",
    tenant_scoped,
    searchable
)]
pub trait TypedSearchNoteRepository {}

#[test]
fn a_typed_tenant_field_scopes_the_search_index() {
    use autumn_web::search::SearchIndexed;
    // A `TenantId` column must scope the index and stamp each document, or a
    // search backend would read every tenant's documents.
    assert!(TypedSearchNote::index_definition().tenant_scoped);
    let row = TypedSearchNote {
        id: 7,
        title: "t".to_owned(),
        tenant_id: TenantId::new("acme"),
    };
    assert_eq!(row.search_document().tenant_id, Some(TenantId::new("acme")));
}

#[autumn_web::model(table = "typed_notes")]
pub struct TypedNote {
    #[id]
    pub id: i64,
    pub content: String,
    #[default]
    pub tenant_id: TenantId,
}

#[autumn_web::repository(TypedNote, table = "typed_notes", tenant_scoped)]
pub trait TypedNoteRepository {}

#[autumn_web::model(table = "typed_lock_notes")]
pub struct TypedLockNote {
    #[id]
    pub id: i64,
    pub content: String,
    #[default]
    pub tenant_id: TenantId,
    #[lock_version]
    pub lock_version: i64,
}

#[autumn_web::repository(TypedLockNote, table = "typed_lock_notes", tenant_scoped)]
pub trait TypedLockNoteRepository {}

async fn boot_pool(db_name: &str) -> SqlitePool {
    let config = DatabaseConfig {
        url: Some(format!("sqlite://file:{db_name}?mode=memory&cache=shared")),
        primary_pool_size: Some(1),
        ..Default::default()
    };
    let pool: SqlitePool = create_pool(&config)
        .expect("sqlite pool builds")
        .expect("a url is configured");
    let mut conn = pool.get().await.expect("checkout");
    for ddl in [
        "CREATE TABLE typed_notes (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         content TEXT NOT NULL, tenant_id TEXT NOT NULL)",
        "CREATE TABLE typed_lock_notes (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         content TEXT NOT NULL, tenant_id TEXT NOT NULL, \
         lock_version BIGINT NOT NULL DEFAULT 1)",
    ] {
        diesel::sql_query(ddl)
            .execute(&mut *conn)
            .await
            .expect("create table");
    }
    drop(conn);
    pool
}

fn new_note(content: &str) -> NewTypedNote {
    NewTypedNote {
        content: content.to_owned(),
    }
}

#[tokio::test]
async fn a_typed_tenant_id_is_stamped_on_save_and_read_back() {
    let repo = PgTypedNoteRepository::with_pool_untracked(boot_pool("typed_save").await);

    let saved = with_tenant("acme", repo.save(&new_note("hello")))
        .await
        .expect("save");
    assert_eq!(saved.tenant_id, TenantId::new("acme"));

    let found = with_tenant("acme", repo.find_by_id(saved.id))
        .await
        .expect("find")
        .expect("acme sees its row");
    assert_eq!(found.tenant_id, "acme");

    let hidden = with_tenant("globex", repo.find_by_id(saved.id))
        .await
        .expect("find");
    assert!(hidden.is_none(), "globex must not see acme's row");
}

#[tokio::test]
async fn list_update_and_delete_stay_inside_the_tenant() {
    let repo = PgTypedNoteRepository::with_pool_untracked(boot_pool("typed_crud").await);

    let acme = with_tenant("acme", repo.save(&new_note("a1")))
        .await
        .expect("save acme");
    with_tenant("globex", repo.save(&new_note("g1")))
        .await
        .expect("save globex");

    let listed = with_tenant("acme", repo.find_all()).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].tenant_id, "acme");

    let update = UpdateTypedNote {
        content: Patch::Set("a2".to_owned()),
        ..Default::default()
    };
    let cross = with_tenant("globex", repo.update(acme.id, &update)).await;
    assert!(cross.is_err(), "globex cannot update acme's row");

    let updated = with_tenant("acme", repo.update(acme.id, &update))
        .await
        .expect("update");
    assert_eq!(updated.content, "a2");
    assert_eq!(updated.tenant_id, "acme");

    with_tenant("acme", repo.delete_by_id(acme.id))
        .await
        .expect("delete");
    let left = with_tenant("acme", repo.count()).await.expect("count");
    assert_eq!(left, 0);
    let globex_left = with_tenant("globex", repo.count()).await.expect("count");
    assert_eq!(globex_left, 1);
}

#[tokio::test]
async fn the_scoped_query_builder_keeps_the_typed_tenant_scope() {
    use autumn_web::reexports::diesel::prelude::*;

    let repo = PgTypedNoteRepository::with_pool_untracked(boot_pool("typed_query").await);
    with_tenant("acme", repo.save(&new_note("shared")))
        .await
        .expect("save acme");
    with_tenant("globex", repo.save(&new_note("shared")))
        .await
        .expect("save globex");

    // The filter matches the rows of both tenants. The scope keeps acme's row only.
    let rows = with_tenant(
        "acme",
        repo.query()
            .filter(TypedNote::content.eq("shared"))
            .order(TypedNote::id.asc())
            .load(),
    )
    .await
    .expect("scoped load");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tenant_id, "acme");

    let all = repo
        .across_tenants()
        .query()
        .filter(TypedNote::content.eq("shared"))
        .load()
        .await
        .expect("cross-tenant load");
    assert_eq!(all.len(), 2);
}

#[tokio::test]
async fn bulk_writes_stamp_and_scope_a_typed_tenant_id() {
    let repo = PgTypedNoteRepository::with_pool_untracked(boot_pool("typed_bulk").await);

    let many = with_tenant("acme", repo.save_many(&[new_note("b1"), new_note("b2")]))
        .await
        .expect("save_many");
    assert_eq!(many.len(), 2);
    assert!(many.iter().all(|n| n.tenant_id == "acme"));

    let ids: Vec<i64> = many.iter().map(|n| n.id).collect();
    let update = UpdateTypedNote {
        content: Patch::Set("bx".to_owned()),
        ..Default::default()
    };
    let cross = with_tenant("globex", repo.update_many(&ids, &update))
        .await
        .unwrap_or_default();
    assert!(cross.is_empty(), "globex updates none of acme's rows");

    let mut hijack = many[0].clone();
    hijack.content = "hijacked".to_owned();
    let upserted = with_tenant("globex", repo.upsert_many(&[hijack]))
        .await
        .expect("cross-tenant upsert filters");
    assert!(upserted.is_empty());

    with_tenant("acme", repo.delete_many(&ids))
        .await
        .expect("delete_many");
    let left = with_tenant("acme", repo.count()).await.expect("count");
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_typed_tenant_id_works_with_an_optimistic_lock() {
    let repo = PgTypedLockNoteRepository::with_pool_untracked(boot_pool("typed_lock").await);

    let saved = with_tenant(
        "acme",
        repo.save(&NewTypedLockNote {
            content: "v1".to_owned(),
        }),
    )
    .await
    .expect("save");
    assert_eq!(saved.tenant_id, "acme");

    let updated = with_tenant(
        "acme",
        repo.update(
            saved.id,
            &UpdateTypedLockNote {
                content: Patch::Set("v2".to_owned()),
                lock_version: saved.lock_version,
                ..Default::default()
            },
        ),
    )
    .await
    .expect("update");
    assert_eq!(updated.lock_version, saved.lock_version + 1);
    assert_eq!(updated.tenant_id, "acme");
}

/// Issue #4301: an update that sets no column returns the row of its own
/// tenant. The row of another tenant is a 404.
#[tokio::test]
async fn an_update_with_no_fields_stays_in_its_tenant() {
    let pool = boot_pool("typed_empty_update").await;
    let repo = PgTypedNoteRepository::with_pool_untracked(pool);
    let created = with_tenant("a", repo.save(&new_note("x")))
        .await
        .expect("save");
    let empty = UpdateTypedNote::default();

    let own = with_tenant("a", repo.update(created.id, &empty))
        .await
        .expect("the tenant's own row");
    assert_eq!(own.content, "x");
    let own = with_tenant("a", repo.update_many(&[created.id], &empty))
        .await
        .expect("the tenant's own rows");
    assert_eq!(own.len(), 1);

    let foreign = with_tenant("b", repo.update(created.id, &empty))
        .await
        .expect_err("another tenant's row");
    assert_eq!(foreign.status().as_u16(), 404, "{foreign}");
    let foreign = with_tenant("b", repo.update_many(&[created.id], &empty))
        .await
        .expect("no rows");
    assert!(foreign.is_empty());

    let all = repo.across_tenants();
    let row = all.update(created.id, &empty).await.expect("any tenant");
    assert_eq!(row.tenant_id, TenantId::new("a"));
    let rows = all.update_many(&[created.id], &empty).await;
    assert_eq!(rows.expect("any tenant").len(), 1);
}
