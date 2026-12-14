//! A `#[model]` may declare `tenant_id: TenantId` (ADR 0057, stage 3b).
//!
//! Each repository below turns on one generated path that reads or writes
//! the tenant field: hooks, version history, the ledger, full-text search
//! and a nullable tenant column. The file compiles only if every path
//! accepts the typed field. `on_postgres` runs each path on Postgres
//! (Docker); `sqlite_typed_tenant_id` runs the CRUD surface.

use autumn_web::tenancy::TenantId;
use autumn_web::time::civil;

mod schema {
    autumn_web::reexports::diesel::table! {
        tt_hooked (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_versioned (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_ledgered (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Text,
            deleted_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_searched (id) {
            id -> Int8,
            title -> Text,
            tenant_id -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        tt_optional (id) {
            id -> Int8,
            body -> Text,
            tenant_id -> Nullable<Text>,
        }
    }
}

use schema::{tt_hooked, tt_ledgered, tt_optional, tt_searched, tt_versioned};

#[autumn_web::model(table = "tt_hooked")]
pub struct TtHooked {
    #[id]
    pub id: i64,
    pub body: String,
    #[default]
    pub tenant_id: TenantId,
}

// Only the generated repository names this type, and builds it through
// `Default`, which the dead-code lint does not count as a construction.
#[allow(dead_code)]
#[derive(Clone, Default)]
pub struct TtHooks;

impl autumn_web::hooks::MutationHooks for TtHooks {
    type Model = TtHooked;
    type NewModel = NewTtHooked;
    type UpdateModel = UpdateTtHooked;
}

#[autumn_web::repository(TtHooked, table = "tt_hooked", tenant_scoped, hooks = TtHooks)]
pub trait TtHookedRepository {}

#[autumn_web::model(table = "tt_versioned")]
pub struct TtVersioned {
    #[id]
    pub id: i64,
    pub body: String,
    #[default]
    pub tenant_id: TenantId,
}

#[autumn_web::repository(TtVersioned, table = "tt_versioned", tenant_scoped, versioned = true)]
pub trait TtVersionedRepository {}

#[autumn_web::model(table = "tt_ledgered")]
pub struct TtLedgered {
    #[id]
    pub id: i64,
    pub body: String,
    pub tenant_id: TenantId,
    #[default]
    pub deleted_at: Option<civil::DateTime>,
}

#[autumn_web::repository(
    TtLedgered,
    table = "tt_ledgered",
    tenant_scoped,
    soft_delete,
    ledgered = true
)]
pub trait TtLedgeredRepository {}

#[autumn_web::model(table = "tt_searched")]
#[searchable(language = "english")]
pub struct TtSearched {
    #[id]
    pub id: i64,
    #[searchable(weight = "A")]
    pub title: String,
    #[default]
    pub tenant_id: TenantId,
}

#[autumn_web::repository(TtSearched, table = "tt_searched", tenant_scoped, searchable)]
pub trait TtSearchedRepository {}

#[autumn_web::model(table = "tt_optional")]
pub struct TtOptional {
    #[id]
    pub id: i64,
    pub body: String,
    #[default]
    pub tenant_id: Option<TenantId>,
}

#[autumn_web::repository(TtOptional, table = "tt_optional", tenant_scoped)]
pub trait TtOptionalRepository {}

#[test]
fn a_typed_tenant_field_round_trips_through_serde() {
    let row = TtHooked {
        id: 1,
        body: "b".to_owned(),
        tenant_id: TenantId::new("acme"),
    };
    let json = serde_json::to_value(&row).expect("serialize");
    assert_eq!(json["tenant_id"], "acme");
    let back: TtHooked = serde_json::from_value(json).expect("deserialize");
    assert_eq!(back.tenant_id, "acme");
}

/// The generated paths above, run on Postgres: each stamps the scope's tenant
/// on a typed field and keeps one tenant's rows, history, ledger chain and
/// search hits out of another tenant's reads.
mod on_postgres {
    use super::*;
    use autumn_web::hooks::Patch;
    use autumn_web::pagination::PageRequest;
    use autumn_web::tenancy::with_tenant;
    use autumn_web::version_history::VersionFilter;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;
    use diesel_async::{AsyncPgConnection, SimpleAsyncConnection as _};
    use testcontainers::ImageExt as _;
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::postgres::Postgres;

    const DDL: &[&str] = &[
        "CREATE TABLE tt_hooked (id BIGSERIAL PRIMARY KEY, body TEXT NOT NULL, tenant_id TEXT NOT NULL)",
        "CREATE TABLE tt_versioned (id BIGSERIAL PRIMARY KEY, body TEXT NOT NULL, tenant_id TEXT NOT NULL)",
        "CREATE TABLE tt_ledgered (id BIGSERIAL PRIMARY KEY, body TEXT NOT NULL, tenant_id TEXT NOT NULL, \
         deleted_at TIMESTAMP)",
        "CREATE TABLE tt_searched (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, tenant_id TEXT NOT NULL, \
         search_vector tsvector GENERATED ALWAYS AS \
         (setweight(to_tsvector('english', coalesce(title, '')), 'A')) STORED)",
        "CREATE TABLE tt_optional (id BIGSERIAL PRIMARY KEY, body TEXT NOT NULL, tenant_id TEXT)",
        include_str!(
            "../../version_history_migrations/20260526000000_create_version_history/up.sql"
        ),
        include_str!(
            "../../version_history_migrations/20260826000000_create_ledger_revisions/up.sql"
        ),
        include_str!(
            "../../version_history_migrations/20260901213107_create_ledger_high_water/up.sql"
        ),
    ];

    async fn setup_pool() -> (
        Pool<AsyncPgConnection>,
        testcontainers::ContainerAsync<Postgres>,
    ) {
        // Generated columns (the search vector) need Postgres 12 or later.
        let container = Postgres::default()
            .with_tag("16-alpine")
            .start()
            .await
            .expect("failed to start postgres container");
        let host = container.get_host().await.expect("host");
        let port = container.get_host_port_ipv4(5432).await.expect("port");
        let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
        let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
        let pool = Pool::builder(manager).max_size(4).build().expect("pool");
        let mut conn = pool.get().await.expect("conn");
        for ddl in DDL {
            conn.batch_execute(ddl)
                .await
                .unwrap_or_else(|err| panic!("apply DDL: {err}\n{ddl}"));
        }
        drop(conn);
        (pool, container)
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn every_typed_tenant_path_stamps_and_isolates_on_postgres() {
        let (pool, _container) = setup_pool().await;
        hooks_and_history(&pool).await;
        ledger_chain(&pool).await;
        search_and_nullable(&pool).await;
        no_tenant_fails_closed(&pool).await;
    }

    async fn hooks_and_history(pool: &Pool<AsyncPgConnection>) {
        // Hooks: the hooked save stamps the tenant; another tenant cannot update.
        let hooked = PgTtHookedRepository::with_pool_untracked(pool.clone());
        let row = with_tenant("acme", hooked.save(&NewTtHooked { body: "h".into() }))
            .await
            .expect("hooked save");
        assert_eq!(row.tenant_id, "acme");
        let change = UpdateTtHooked {
            body: Patch::Set("x".into()),
        };
        assert!(
            with_tenant("globex", hooked.update(row.id, &change))
                .await
                .is_err()
        );
        let listed = with_tenant("globex", hooked.find_all())
            .await
            .expect("list");
        assert!(listed.is_empty(), "globex lists none of acme's rows");

        // Version history: the owner reads it, another tenant reads nothing.
        let versioned = PgTtVersionedRepository::with_pool_untracked(pool.clone());
        let row = with_tenant(
            "acme",
            versioned.save(&NewTtVersioned { body: "v1".into() }),
        )
        .await
        .expect("versioned save");
        assert_eq!(row.tenant_id, "acme");
        let change = UpdateTtVersioned {
            body: Patch::Set("v2".into()),
        };
        with_tenant("acme", versioned.update(row.id, &change))
            .await
            .expect("versioned update");
        let own = with_tenant(
            "acme",
            versioned.version_history(row.id, VersionFilter::default()),
        )
        .await
        .expect("history");
        assert_eq!(own.total, 2);
        let other = with_tenant(
            "globex",
            versioned.version_history(row.id, VersionFilter::default()),
        )
        .await
        .expect("history");
        assert_eq!(other.total, 0, "globex reads none of acme's history");
    }

    async fn ledger_chain(pool: &Pool<AsyncPgConnection>) {
        // Ledger: the scope's tenant wins over the one the app put in the
        // insert, the chain verifies, and another tenant sees no revision.
        let ledgered = PgTtLedgeredRepository::with_pool_untracked(pool.clone());
        let row = with_tenant(
            "acme",
            ledgered.save(&NewTtLedgered {
                body: "l1".into(),
                tenant_id: TenantId::new("globex"),
            }),
        )
        .await
        .expect("ledgered save");
        assert_eq!(row.tenant_id, "acme");
        let change = UpdateTtLedgered {
            body: Patch::Set("l2".into()),
            ..Default::default()
        };
        with_tenant("acme", ledgered.update(row.id, &change))
            .await
            .expect("ledgered update");
        with_tenant("acme", ledgered.delete_by_id(row.id))
            .await
            .expect("soft delete");
        with_tenant("acme", ledgered.restore(row.id))
            .await
            .expect("restore");
        let revisions = with_tenant("acme", ledgered.ledger_revisions(row.id))
            .await
            .expect("revisions");
        assert_eq!(revisions.len(), 4);
        assert!(
            revisions
                .iter()
                .all(|r| r.tenant_id == Some(TenantId::new("acme")))
        );
        let verified = with_tenant("acme", ledgered.ledger_verify(row.id))
            .await
            .expect("verify");
        assert!(verified.is_intact());
        let hidden = with_tenant("globex", ledgered.ledger_revisions(row.id))
            .await
            .expect("revisions");
        assert!(hidden.is_empty(), "globex reads none of acme's chain");
        assert!(
            with_tenant("globex", ledgered.delete_by_id(row.id))
                .await
                .is_err()
        );
    }

    async fn search_and_nullable(pool: &Pool<AsyncPgConnection>) {
        // Search: each tenant pages through its own hits, with its own total.
        let searched = PgTtSearchedRepository::with_pool_untracked(pool.clone());
        for tenant in ["acme", "globex"] {
            for i in 0..3 {
                with_tenant(
                    tenant,
                    searched.save(&NewTtSearched {
                        title: format!("rust widget {i}"),
                    }),
                )
                .await
                .expect("searched save");
            }
        }
        for tenant in ["acme", "globex"] {
            let mut seen = Vec::new();
            for page in 1..=2 {
                let hits = with_tenant(
                    tenant,
                    searched.search_page("widget", &PageRequest::new(page, 2)),
                )
                .await
                .expect("search_page");
                assert_eq!(hits.total_elements, 3, "{tenant} page {page}");
                seen.extend(hits.content);
            }
            assert_eq!(seen.len(), 3);
            assert!(seen.iter().all(|hit| hit.tenant_id == tenant));
        }

        // A nullable typed column: stamped and scoped the same way.
        let optional = PgTtOptionalRepository::with_pool_untracked(pool.clone());
        let row = with_tenant("acme", optional.save(&NewTtOptional { body: "o".into() }))
            .await
            .expect("optional save");
        assert_eq!(row.tenant_id, Some(TenantId::new("acme")));
        let count = with_tenant("globex", optional.count())
            .await
            .expect("count");
        assert_eq!(count, 0, "globex counts none of acme's rows");
    }

    async fn no_tenant_fails_closed(pool: &Pool<AsyncPgConnection>) {
        let hooked = PgTtHookedRepository::with_pool_untracked(pool.clone());
        let versioned = PgTtVersionedRepository::with_pool_untracked(pool.clone());
        let ledgered = PgTtLedgeredRepository::with_pool_untracked(pool.clone());
        let searched = PgTtSearchedRepository::with_pool_untracked(pool.clone());
        let optional = PgTtOptionalRepository::with_pool_untracked(pool.clone());

        // No tenant in scope fails closed on every path.
        assert!(hooked.find_all().await.is_err());
        assert!(
            versioned
                .version_history(1, VersionFilter::default())
                .await
                .is_err()
        );
        assert!(ledgered.ledger_revisions(1).await.is_err());
        assert!(
            searched
                .search_page("widget", &PageRequest::new(1, 2))
                .await
                .is_err()
        );
        assert!(optional.count().await.is_err());
    }
}
