//! CTF — the generated list endpoint stays inside the caller's tenant.
//!
//! **Attacker**: the admin of tenant B. Any customer of a multi-tenant app
//! has one: it is the first account of their own organisation.
//!
//! **App shape**: `#[repository(tenant_scoped, api = ..., policy = ...,
//! scope = ...)]` with the `Scope` that `docs/guide/authorization.md` shows:
//! an admin sees every row, everyone else sees their own.
//!
//! **Defender**: the `GET <api>` handler that `#[repository]` generates. Every
//! other read of a `tenant_scoped` repository adds the tenant predicate. The
//! app's `Scope` writes its own query, so the handler must apply the
//! repository's rules to what the scope returns.
//!
//! **Flag**: tenant A's sentinel row, in tenant B's list.
//!
//! The same handler must hide the rows that `soft_delete` hides from every
//! other read.
//!
//! Needs Docker for Postgres.

use std::collections::HashMap;

use autumn_web::authorization::{BoxFuture, Policy, PolicyContext, Scope};
use autumn_web::config::AutumnConfig;
use autumn_web::prelude::*;
use autumn_web::session::{MemoryStore, SessionConfig, SessionLayer, SessionStore};
use autumn_web::tenancy::{TenantId, with_tenant};
use autumn_web::test::{TestApp, TestClient};
use diesel::prelude::*;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use http::StatusCode;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

const TENANT_A_SENTINEL: &str = "tenant-a-sentinel-scope-list";

diesel::table! {
    scope_list_docs (id) {
        id -> Int8,
        title -> Text,
        author_id -> Int8,
        tenant_id -> Text,
        deleted_at -> Nullable<Timestamp>,
    }
}

#[autumn_web::model(table = "scope_list_docs")]
pub struct ScopeListDoc {
    #[id]
    pub id: i64,
    pub title: String,
    pub author_id: i64,
    #[default]
    pub tenant_id: TenantId,
    #[default]
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(
    ScopeListDoc,
    table = "scope_list_docs",
    tenant_scoped,
    soft_delete,
    api = "/api/docs",
    policy = DocPolicy,
    scope = DocScope,
)]
pub trait ScopeListDocRepository {}

#[derive(Default, Clone)]
pub struct DocPolicy;

impl Policy<ScopeListDoc> for DocPolicy {
    fn can_show<'a>(
        &'a self,
        _ctx: &'a PolicyContext,
        _doc: &'a ScopeListDoc,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

/// The guide's `PostScope`, for this model.
#[derive(Default, Clone)]
pub struct DocScope;

impl Scope<ScopeListDoc> for DocScope {
    fn list<'a>(
        &'a self,
        ctx: &'a PolicyContext,
        conn: &'a mut AsyncPgConnection,
    ) -> BoxFuture<'a, AutumnResult<Vec<ScopeListDoc>>> {
        Box::pin(async move {
            if ctx.has_role("admin") {
                scope_list_docs::table.load(conn).await.map_err(Into::into)
            } else if let Some(uid) = ctx.user_id_i64() {
                scope_list_docs::table
                    .filter(scope_list_docs::author_id.eq(uid))
                    .load(conn)
                    .await
                    .map_err(Into::into)
            } else {
                Ok(Vec::new())
            }
        })
    }
}

async fn setup_pool() -> (
    Pool<AsyncPgConnection>,
    testcontainers::ContainerAsync<Postgres>,
) {
    let container = Postgres::default().start().await.expect("start postgres");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(5).build().expect("pool");
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(
        "CREATE TABLE scope_list_docs (
            id BIGSERIAL PRIMARY KEY,
            title TEXT NOT NULL,
            author_id BIGINT NOT NULL,
            tenant_id TEXT NOT NULL,
            deleted_at TIMESTAMP NULL
        )",
    )
    .execute(&mut conn)
    .await
    .expect("create table");
    drop(conn);
    (pool, container)
}

/// Saves a row through the repository, which stamps the tenant.
async fn seed(pool: &Pool<AsyncPgConnection>, tenant: &str, title: &str, author_id: i64) -> i64 {
    let repo = PgScopeListDocRepository::with_pool_untracked(pool.clone());
    with_tenant(tenant, async {
        repo.save(&NewScopeListDoc {
            title: title.to_owned(),
            author_id,
        })
        .await
        .expect("seed row")
        .id
    })
    .await
}

async fn seed_session(store: &MemoryStore, sid: &str, user_id: &str, role: Option<&str>) {
    let mut data = HashMap::from([("user_id".to_owned(), user_id.to_owned())]);
    if let Some(role) = role {
        data.insert("role".to_owned(), role.to_owned());
    }
    store.save(&sid.into(), data).await.expect("seed session");
}

fn tenancy_config() -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.tenancy.enabled = true;
    "subdomain".clone_into(&mut config.tenancy.source);
    config.tenancy.base_domain = Some("example.test".to_owned());
    config.security.trusted_hosts.hosts = vec![
        "tenant-a.example.test".to_owned(),
        "tenant-b.example.test".to_owned(),
    ];
    config
}

fn client(pool: Pool<AsyncPgConnection>, store: MemoryStore, config: AutumnConfig) -> TestClient {
    TestApp::new()
        .config(config)
        .with_db(pool)
        .routes(routes![scope_list_doc_api_list, scope_list_doc_api_get])
        .policy::<ScopeListDoc, _>(DocPolicy)
        .scope::<ScopeListDoc, _>(DocScope)
        .layer(SessionLayer::new(store, SessionConfig::default()))
        .build()
}

async fn get(
    client: &TestClient,
    path: &str,
    tenant: &str,
    sid: &str,
) -> (StatusCode, serde_json::Value) {
    let response = client
        .get(path)
        .header("Host", &format!("{tenant}.example.test"))
        .header("Cookie", &format!("autumn.sid={sid}"))
        .header("Accept", "application/json")
        .send()
        .await;
    (response.status, response.json())
}

fn titles(page: &serde_json::Value) -> Vec<&str> {
    page["content"]
        .as_array()
        .unwrap_or_else(|| panic!("a page envelope: {page}"))
        .iter()
        .map(|row| row["title"].as_str().expect("title"))
        .collect()
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_tenant_admin_lists_only_their_own_tenant() {
    let (pool, _container) = setup_pool().await;
    let secret = seed(&pool, "tenant-a", TENANT_A_SENTINEL, 1).await;
    seed(&pool, "tenant-b", "tenant b doc", 2).await;
    let store = MemoryStore::new();
    seed_session(&store, "admin-b", "2", Some("admin")).await;
    let client = client(pool, store, tenancy_config());

    // The sibling read of the same row refuses it.
    let (status, _) = get(
        &client,
        &format!("/api/docs/{secret}"),
        "tenant-b",
        "admin-b",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, page) = get(&client, "/api/docs", "tenant-b", "admin-b").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        titles(&page),
        ["tenant b doc"],
        "tenant B's admin read another tenant's rows: {page}"
    );
    // The total would tell how many rows other tenants have.
    assert_eq!(page["total_elements"], 1, "{page}");
}

/// A user who belongs to two tenants sees, in each, the rows of that tenant.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_owner_filter_does_not_cross_tenants() {
    let (pool, _container) = setup_pool().await;
    seed(&pool, "tenant-a", TENANT_A_SENTINEL, 7).await;
    seed(&pool, "tenant-b", "tenant b doc", 7).await;
    let store = MemoryStore::new();
    seed_session(&store, "member", "7", None).await;
    let client = client(pool, store, tenancy_config());

    let (_, page) = get(&client, "/api/docs", "tenant-b", "member").await;
    assert_eq!(titles(&page), ["tenant b doc"], "{page}");
    let (_, page) = get(&client, "/api/docs", "tenant-a", "member").await;
    assert_eq!(titles(&page), [TENANT_A_SENTINEL], "{page}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_list_hides_soft_deleted_rows() {
    let (pool, _container) = setup_pool().await;
    let trashed = seed(&pool, "tenant-b", "trashed", 2).await;
    seed(&pool, "tenant-b", "live", 2).await;
    let repo = PgScopeListDocRepository::with_pool_untracked(pool.clone());
    with_tenant("tenant-b", repo.delete_by_id(trashed))
        .await
        .expect("soft delete");
    let store = MemoryStore::new();
    seed_session(&store, "admin-b", "2", Some("admin")).await;
    let client = client(pool, store, tenancy_config());

    let (_, page) = get(&client, "/api/docs", "tenant-b", "admin-b").await;
    assert_eq!(titles(&page), ["live"], "{page}");
    assert_eq!(page["total_elements"], 1, "{page}");
}

/// With no tenant, a finder fails. So does the list.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_list_fails_closed_without_a_tenant() {
    let (pool, _container) = setup_pool().await;
    seed(&pool, "tenant-a", TENANT_A_SENTINEL, 1).await;
    let store = MemoryStore::new();
    seed_session(&store, "admin", "1", Some("admin")).await;
    let mut config = tenancy_config();
    config.tenancy.enabled = false;
    let client = client(pool, store, config);

    let (status, body) = get(&client, "/api/docs", "tenant-a", "admin").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(!body.to_string().contains(TENANT_A_SENTINEL), "{body}");
}
