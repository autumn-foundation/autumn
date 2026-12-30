//! Typed column consts and the scoped query builder, `repo.query()`.
//!
//! The seeded tests need Docker (testcontainers) and are `#[ignore]`d. The
//! other tests run without a database. They prove that the surface exists
//! and that the builder reads through the read route.

#![cfg(feature = "db")]
#![allow(clippy::must_use_candidate, clippy::missing_const_for_fn)]

use autumn_web::AppState;
use autumn_web::config::{DatabaseConfig, ReplicaFallback};
use autumn_web::db;
use autumn_web::db::prelude::*;
use autumn_web::reexports::axum::extract::FromRequestParts;
use autumn_web::reexports::http::Request;
use autumn_web::repository::{NamedScope, ReadRoute};
use autumn_web::tenancy::with_tenant;
use diesel_async::AsyncPgConnection;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

// ── Plain model ───────────────────────────────────────────────────────────────

diesel::table! {
    test_scoped_posts (id) {
        id -> Int8,
        title -> Text,
        votes -> Int8,
        rank -> Int4,
    }
}

#[autumn_web::model(table = "test_scoped_posts")]
pub struct ScopedPost {
    #[id]
    pub id: i64,
    pub title: String,
    pub votes: i64,
    pub rank: i32,
}

impl ScopedPost {
    /// A named scope: posts with more than 100 votes.
    pub fn popular() -> NamedScope<test_scoped_posts::table> {
        NamedScope::new(Self::votes.gt(100))
    }
}

#[autumn_web::repository(ScopedPost, table = "test_scoped_posts")]
pub trait ScopedPostRepository {}

// ── Tenant-scoped model ───────────────────────────────────────────────────────

diesel::table! {
    test_scoped_tenant_posts (id) {
        id -> Int8,
        title -> Text,
        votes -> Int8,
        tenant_id -> Text,
    }
}

#[autumn_web::model(table = "test_scoped_tenant_posts")]
pub struct ScopedTenantPost {
    #[id]
    pub id: i64,
    pub title: String,
    pub votes: i64,
    #[default]
    #[allow(deprecated)]
    pub tenant_id: String,
}

#[autumn_web::repository(ScopedTenantPost, table = "test_scoped_tenant_posts", tenant_scoped)]
pub trait ScopedTenantPostRepository {}

// ── Soft-delete model ─────────────────────────────────────────────────────────

diesel::table! {
    test_scoped_soft_posts (id) {
        id -> Int8,
        title -> Text,
        votes -> Int8,
        deleted_at -> Nullable<Timestamp>,
    }
}

#[autumn_web::model(table = "test_scoped_soft_posts")]
pub struct ScopedSoftPost {
    #[id]
    pub id: i64,
    pub title: String,
    pub votes: i64,
    #[default]
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(ScopedSoftPost, table = "test_scoped_soft_posts", soft_delete)]
pub trait ScopedSoftPostRepository {}

// ── Reserved field names ──────────────────────────────────────────────────────

diesel::table! {
    test_scoped_employees (id) {
        id -> Int8,
        dependents -> Int4,
        factory -> Text,
    }
}

/// `dependents` and `factory` are framework items on the model. These fields
/// get no column const, so the generated repository still compiles.
#[autumn_web::model(table = "test_scoped_employees")]
pub struct ScopedEmployee {
    #[id]
    pub id: i64,
    pub dependents: i32,
    pub factory: String,
}

#[autumn_web::repository(ScopedEmployee, table = "test_scoped_employees")]
pub trait ScopedEmployeeRepository {}

// ── Per-field opt-out ─────────────────────────────────────────────────────────

diesel::table! {
    test_scoped_members (id) {
        id -> Int8,
        role -> Text,
        email -> Text,
    }
}

/// `role()` has the name of the `role` field. `#[no_column_const]` keeps the
/// const off that one field, so the model compiles and the other consts stay.
#[autumn_web::model(table = "test_scoped_members")]
pub struct ScopedMember {
    #[id]
    pub id: i64,
    #[no_column_const]
    pub role: String,
    pub email: String,
}

impl ScopedMember {
    pub fn role(&self) -> &str {
        &self.role
    }
}

#[autumn_web::repository(ScopedMember, table = "test_scoped_members")]
pub trait ScopedMemberRepository {}

// ── Setup ─────────────────────────────────────────────────────────────────────

const CREATE_TABLES: [&str; 3] = [
    "CREATE TABLE IF NOT EXISTS test_scoped_posts \
     (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, votes BIGINT NOT NULL, \
      rank INT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS test_scoped_tenant_posts \
     (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, votes BIGINT NOT NULL, \
      tenant_id TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS test_scoped_soft_posts \
     (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, votes BIGINT NOT NULL, \
      deleted_at TIMESTAMP)",
];

fn pool_for(url: &str) -> Pool<AsyncPgConnection> {
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(url);
    Pool::builder(manager).max_size(5).build().expect("pool")
}

async fn create_tables(pool: &Pool<AsyncPgConnection>) {
    let mut conn = pool.get().await.expect("conn");
    for statement in CREATE_TABLES {
        diesel::sql_query(statement)
            .execute(&mut conn)
            .await
            .expect("create table");
    }
}

/// Start Postgres and return a pool on the `postgres` database and the URL
/// of the server, without a database name.
async fn setup() -> (
    Pool<AsyncPgConnection>,
    String,
    testcontainers::ContainerAsync<Postgres>,
) {
    let container = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let server = format!("postgres://postgres:postgres@{host}:{port}");
    let pool = pool_for(&format!("{server}/postgres"));
    create_tables(&pool).await;
    (pool, server, container)
}

fn build_repo(pool: Pool<AsyncPgConnection>, route: ReadRoute) -> PgScopedPostRepository {
    PgScopedPostRepository {
        pool,
        __autumn_read_route: route,
        __autumn_statement_timeout_ms: None,
        __autumn_slow_threshold: std::time::Duration::from_millis(500),
        __autumn_route: None,
    }
}

fn build_tenant_repo(pool: Pool<AsyncPgConnection>) -> PgScopedTenantPostRepository {
    PgScopedTenantPostRepository {
        pool,
        across_tenants: false,
        __autumn_read_route: ReadRoute::Primary,
        __autumn_statement_timeout_ms: None,
        __autumn_slow_threshold: std::time::Duration::from_millis(500),
        __autumn_route: None,
    }
}

fn build_soft_repo(pool: Pool<AsyncPgConnection>) -> PgScopedSoftPostRepository {
    PgScopedSoftPostRepository {
        pool,
        __autumn_read_route: ReadRoute::Primary,
        __autumn_statement_timeout_ms: None,
        __autumn_slow_threshold: std::time::Duration::from_millis(500),
        __autumn_route: None,
    }
}

async fn seed_posts(repo: &PgScopedPostRepository, rows: &[(&str, i64, i32)]) {
    let new: Vec<NewScopedPost> = rows
        .iter()
        .map(|&(title, votes, rank)| NewScopedPost {
            title: title.to_owned(),
            votes,
            rank,
        })
        .collect();
    repo.save_many(&new).await.expect("seed posts");
}

async fn seed_tenant(repo: &PgScopedTenantPostRepository, tenant: &str, rows: &[(&str, i64)]) {
    let new: Vec<NewScopedTenantPost> = rows
        .iter()
        .map(|&(title, votes)| NewScopedTenantPost {
            title: title.to_owned(),
            votes,
        })
        .collect();
    with_tenant(tenant.to_owned(), async {
        repo.save_many(&new).await.expect("seed tenant posts");
    })
    .await;
}

fn titles<T>(rows: &[T], title: impl Fn(&T) -> &str) -> Vec<String> {
    rows.iter().map(|row| title(row).to_owned()).collect()
}

// ── No database ───────────────────────────────────────────────────────────────

/// The column consts are the Diesel columns, and the builder exists on each
/// kind of repository.
#[test]
fn column_consts_and_the_query_builder_are_generated() {
    fn assert_is_fn<F>(_f: F) {}

    let _: test_scoped_posts::votes = ScopedPost::votes;
    let _: test_scoped_posts::title = ScopedPost::title;
    let _: test_scoped_tenant_posts::tenant_id = ScopedTenantPost::tenant_id;
    let _: test_scoped_soft_posts::deleted_at = ScopedSoftPost::deleted_at;
    assert_is_fn(PgScopedPostRepository::query);
    assert_is_fn(PgScopedTenantPostRepository::query);
    assert_is_fn(PgScopedSoftPostRepository::query);
}

/// A builder chain type-checks with every step the guide shows.
#[test]
fn a_full_builder_chain_type_checks() {
    fn chain(repo: &PgScopedSoftPostRepository) -> impl std::future::Future + '_ {
        repo.query()
            .with_deleted()
            .filter(ScopedSoftPost::votes.gt(100))
            .filter(ScopedSoftPost::title.ne("draft"))
            .order(ScopedSoftPost::votes.desc())
            .then_order_by(ScopedSoftPost::id.asc())
            .limit(20)
            .offset(0)
            .load()
    }
    let _ = chain;
}

/// A reserved field name keeps its `table::column`, and the builder takes it.
#[test]
fn a_reserved_field_name_uses_the_table_column() {
    fn chain(repo: &PgScopedEmployeeRepository) -> impl std::future::Future + '_ {
        repo.query()
            .filter(test_scoped_employees::dependents.gt(2))
            .filter(ScopedEmployee::id.gt(0))
            .load()
    }
    let _ = chain;
}

/// A field with `#[no_column_const]` keeps its `table::column`. The other
/// fields keep their consts, and the method with the field name still works.
#[test]
fn a_field_without_a_column_const_uses_the_table_column() {
    fn chain(repo: &PgScopedMemberRepository) -> impl std::future::Future + '_ {
        repo.query()
            .filter(test_scoped_members::role.eq("admin"))
            .filter(ScopedMember::email.like("%@example.com"))
            .order(ScopedMember::id.asc())
            .load()
    }
    let _ = chain;
    let member = ScopedMember {
        id: 1,
        role: "admin".to_owned(),
        email: "a@example.com".to_owned(),
    };
    assert_eq!(member.role(), "admin");
}

/// A handler future must be `Send`. The builder future is `Send`, also with a
/// named scope and on a tenant-scoped repository.
#[test]
fn the_builder_futures_are_send() {
    fn assert_send<T: Send>(_: &T) {}
    fn plain(repo: &PgScopedPostRepository) {
        assert_send(&repo.query().filter(ScopedPost::popular()).first());
    }
    fn tenant(repo: &PgScopedTenantPostRepository) {
        let hot =
            NamedScope::<test_scoped_tenant_posts::table>::new(ScopedTenantPost::votes.gt(100));
        assert_send(&repo.query().filter(hot).load());
    }
    fn soft(repo: &PgScopedSoftPostRepository) {
        assert_send(&repo.query().with_deleted().limit(1).load());
    }
    let _ = (plain, tenant, soft);
}

const PRIMARY_POOL_SIZE: usize = 5;
const REPLICA_POOL_SIZE: usize = 2;

fn make_pool(database: &str, pool_size: usize) -> Pool<AsyncPgConnection> {
    let config = DatabaseConfig {
        url: Some(format!("postgres://localhost/{database}")),
        pool_size,
        ..Default::default()
    };
    db::create_pool(&config)
        .expect("pool config is valid")
        .expect("url is set")
}

async fn extract<R>(state: &AppState) -> R
where
    R: FromRequestParts<AppState, Rejection = autumn_web::AutumnError>,
{
    let (mut parts, ()) = Request::builder().body(()).expect("request").into_parts();
    R::from_request_parts(&mut parts, state)
        .await
        .expect("repository extraction succeeds")
}

/// The builder uses the read route. With an unready replica and the
/// `FailReadiness` policy, `load()` fails fast before it touches a pool, the
/// same way a finder does.
#[tokio::test]
async fn scoped_query_honors_an_unavailable_read_route() {
    let state = AppState::for_test()
        .with_pool(make_pool("primary", PRIMARY_POOL_SIZE))
        .with_replica_pool(make_pool("replica", REPLICA_POOL_SIZE));
    state
        .probes()
        .configure_replica_dependency(ReplicaFallback::FailReadiness);
    state
        .probes()
        .mark_replica_unready("replica connection failed");

    let repo: PgScopedPostRepository = extract(&state).await;
    assert!(matches!(repo.__autumn_read_route(), ReadRoute::Unavailable));

    let err = repo
        .query()
        .filter(ScopedPost::votes.gt(100))
        .load()
        .await
        .expect_err("the builder must honor the unavailable read route");
    assert!(
        err.to_string().to_lowercase().contains("replica"),
        "the builder reports that the replica is unavailable, got: {err}"
    );
}

/// `load()` applies every step before it takes a connection. With an
/// unavailable read route, each step runs and the read then fails. The
/// `Debug` output names the step count and the soft-delete flag.
#[tokio::test]
async fn every_builder_step_runs_before_the_read_route_check() {
    let state = AppState::for_test()
        .with_pool(make_pool("primary", PRIMARY_POOL_SIZE))
        .with_replica_pool(make_pool("replica", REPLICA_POOL_SIZE));
    state
        .probes()
        .configure_replica_dependency(ReplicaFallback::FailReadiness);
    state
        .probes()
        .mark_replica_unready("replica connection failed");

    let posts: PgScopedPostRepository = extract(&state).await;
    let popular = ScopedPost::popular();
    assert_eq!(format!("{popular:?}"), "NamedScope { .. }");
    let query = posts
        .query()
        .filter(popular)
        .order(ScopedPost::votes.desc())
        .then_order_by(ScopedPost::id.asc())
        .limit(20)
        .offset(10);
    assert_eq!(
        format!("{query:?}"),
        "ScopedQuery { steps: 5, include_deleted: false, .. }"
    );
    let err = query
        .first()
        .await
        .expect_err("the read route is unavailable");
    assert!(err.to_string().to_lowercase().contains("replica"), "{err}");

    let soft: PgScopedSoftPostRepository = extract(&state).await;
    let query = soft.query().with_deleted().limit(1);
    assert_eq!(
        format!("{query:?}"),
        "ScopedQuery { steps: 1, include_deleted: true, .. }"
    );
    let err = query
        .load()
        .await
        .expect_err("the read route is unavailable");
    assert!(err.to_string().to_lowercase().contains("replica"), "{err}");
}

/// A tenant-scoped builder with no tenant context fails. It never runs the
/// query without the tenant predicate.
#[tokio::test]
async fn scoped_query_without_a_tenant_context_fails() {
    let repo = build_tenant_repo(make_pool("primary", PRIMARY_POOL_SIZE));
    let err = repo
        .query()
        .load()
        .await
        .expect_err("no tenant context must fail closed");
    assert!(err.to_string().contains("tenant"), "{err}");
}

// ── Docker ────────────────────────────────────────────────────────────────────

/// Filter, order, limit, offset and `first()` work on a plain repository.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scoped_query_filters_orders_and_limits() {
    let (pool, _server, _container) = setup().await;
    let repo = build_repo(pool, ReadRoute::Primary);
    seed_posts(
        &repo,
        &[("a", 50, 1), ("b", 150, 2), ("c", 300, 3), ("d", 120, 4)],
    )
    .await;

    let rows = repo
        .query()
        .filter(ScopedPost::votes.gt(100))
        .order(ScopedPost::votes.desc())
        .limit(2)
        .load()
        .await
        .expect("load");
    assert_eq!(titles(&rows, |p| &p.title), ["c", "b"]);

    let rows = repo
        .query()
        .filter(ScopedPost::votes.gt(100))
        .order(ScopedPost::rank.asc())
        .then_order_by(ScopedPost::id.asc())
        .offset(1)
        .load()
        .await
        .expect("offset");
    assert_eq!(titles(&rows, |p| &p.title), ["c", "d"]);

    let first = repo
        .query()
        .order(ScopedPost::votes.asc())
        .first()
        .await
        .expect("first");
    assert_eq!(first.map(|p| p.title).as_deref(), Some("a"));

    let none = repo
        .query()
        .filter(ScopedPost::votes.gt(10_000))
        .first()
        .await
        .expect("first on no rows");
    assert!(none.is_none());
}

/// A named scope composes with other filters.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_named_scope_composes_with_filters() {
    let (pool, _server, _container) = setup().await;
    let repo = build_repo(pool, ReadRoute::Primary);
    seed_posts(&repo, &[("a", 50, 1), ("b", 150, 2), ("c", 300, 3)]).await;

    let rows = repo
        .query()
        .filter(ScopedPost::popular())
        .filter(ScopedPost::rank.lt(3))
        .load()
        .await
        .expect("load");
    assert_eq!(titles(&rows, |p| &p.title), ["b"]);
}

/// `repo.query()` on a tenant-scoped repository returns only the current
/// tenant's rows. The filter also matches the other tenant's rows.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scoped_query_returns_only_the_current_tenants_rows() {
    let (pool, _server, _container) = setup().await;
    let repo = build_tenant_repo(pool);
    seed_tenant(&repo, "tenant-a", &[("a-hot", 500), ("a-cold", 5)]).await;
    seed_tenant(&repo, "tenant-b", &[("b-hot", 900), ("b-warm", 200)]).await;

    let rows = with_tenant("tenant-a".to_owned(), async {
        repo.query()
            .filter(ScopedTenantPost::votes.gt(100))
            .order(ScopedTenantPost::votes.desc())
            .load()
            .await
            .expect("tenant-a load")
    })
    .await;
    assert_eq!(titles(&rows, |p| &p.title), ["a-hot"]);
    assert!(rows.iter().all(|p| p.tenant_id == "tenant-a"));

    // `across_tenants()` is the named way out.
    let mut all = with_tenant("tenant-a".to_owned(), async {
        repo.across_tenants()
            .query()
            .filter(ScopedTenantPost::votes.gt(100))
            .load()
            .await
            .expect("across tenants")
    })
    .await;
    all.sort_by_key(|p| p.votes);
    assert_eq!(titles(&all, |p| &p.title), ["b-warm", "a-hot", "b-hot"]);
}

/// A raw SQL `OR` in a filter cannot escape the tenant predicate. The builder
/// puts each filter in parentheses.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_raw_sql_or_filter_cannot_escape_the_tenant_scope() {
    use autumn_web::reexports::diesel::sql_types::Bool;

    let (pool, _server, _container) = setup().await;
    let repo = build_tenant_repo(pool);
    seed_tenant(&repo, "tenant-a", &[("a-1", 1)]).await;
    seed_tenant(&repo, "tenant-b", &[("b-1", 1)]).await;

    let rows = with_tenant("tenant-a".to_owned(), async {
        repo.query()
            .filter(diesel::dsl::sql::<Bool>("FALSE OR TRUE"))
            .load()
            .await
            .expect("load")
    })
    .await;
    assert_eq!(titles(&rows, |p| &p.title), ["a-1"]);
}

/// The builder leaves out soft-deleted rows. `with_deleted()` includes them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scoped_query_excludes_soft_deleted_rows_unless_with_deleted() {
    let (pool, _server, _container) = setup().await;
    let repo = build_soft_repo(pool);
    let saved = repo
        .save_many(&[
            NewScopedSoftPost {
                title: "live".to_owned(),
                votes: 200,
            },
            NewScopedSoftPost {
                title: "gone".to_owned(),
                votes: 300,
            },
        ])
        .await
        .expect("seed");
    let gone = saved
        .iter()
        .find(|p| p.title == "gone")
        .expect("seeded row")
        .id;
    repo.delete_by_id(gone).await.expect("soft delete");

    let live = repo
        .query()
        .filter(ScopedSoftPost::votes.gt(100))
        .load()
        .await
        .expect("load");
    assert_eq!(titles(&live, |p| &p.title), ["live"]);

    let mut all = repo
        .query()
        .with_deleted()
        .filter(ScopedSoftPost::votes.gt(100))
        .load()
        .await
        .expect("load with deleted");
    all.sort_by_key(|p| p.votes);
    assert_eq!(titles(&all, |p| &p.title), ["live", "gone"]);
}

/// The builder's reads go to the replica when the repository's reads do, and
/// `on_primary()` pins them to the primary. The two databases hold different
/// rows, so the result shows which one served the read.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scoped_query_reads_go_to_the_replica_role() {
    let (primary, server, _container) = setup().await;
    {
        let mut conn = primary.get().await.expect("conn");
        diesel::sql_query("CREATE DATABASE scoped_replica")
            .execute(&mut conn)
            .await
            .expect("create replica database");
    }
    let replica = pool_for(&format!("{server}/scoped_replica"));
    create_tables(&replica).await;

    seed_posts(
        &build_repo(primary.clone(), ReadRoute::Primary),
        &[("on-primary", 500, 1)],
    )
    .await;
    seed_posts(
        &build_repo(replica.clone(), ReadRoute::Primary),
        &[("on-replica", 500, 1)],
    )
    .await;

    let repo = build_repo(primary, ReadRoute::ReadPool(replica));
    let rows = repo
        .query()
        .filter(ScopedPost::votes.gt(100))
        .load()
        .await
        .expect("replica read");
    assert_eq!(titles(&rows, |p| &p.title), ["on-replica"]);

    let rows = repo
        .on_primary()
        .query()
        .filter(ScopedPost::votes.gt(100))
        .load()
        .await
        .expect("primary read");
    assert_eq!(titles(&rows, |p| &p.title), ["on-primary"]);
}
