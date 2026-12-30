//! Every hooked `update(id, patch)` locks the row before it reads it.
//!
//! **Requires Docker** to be running.
//!
//! A hooked update loads the current row, runs `before_update` on the merged
//! draft, and writes the whole draft back. Without `SELECT … FOR UPDATE` on
//! that load, a second update that commits while the first is between its
//! read and its write is overwritten by the first one's stale copy of every
//! column it did not touch: a lost update.
//!
//! `#[repository]` emits the hooked update body five times (tenant-scoped or
//! not, with or without `commit_hooks`, and `versioned`), each with a
//! `lock_version` arm and a plain arm. Each test below races two updates of
//! different columns through one of those copies: the first pauses inside
//! `before_update` until the second finishes or a timeout passes. With the
//! row locked, the second waits for the first to commit and then reads its
//! write, so both changes survive.

#![cfg(feature = "db")]
#![allow(clippy::must_use_candidate, clippy::missing_const_for_fn)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use autumn_web::hooks::{MutationContext, MutationHooks, Patch, UpdateDraft};
use autumn_web::tenancy::with_tenant;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;
use tokio::sync::Notify;

/// How long the first update waits inside `before_update` for the second to
/// finish. The second finishes only when the row is not locked, so a passing
/// run pays this once per test.
const PAUSE: Duration = Duration::from_millis(1500);

/// Holds the first update inside `before_update` while the second runs.
#[derive(Default)]
pub struct Gate {
    armed: AtomicBool,
    loaded: Notify,
    second_done: Notify,
}

impl Gate {
    fn armed() -> Arc<Self> {
        let gate = Self::default();
        gate.armed.store(true, Ordering::SeqCst);
        Arc::new(gate)
    }

    /// Called from `before_update`: the first call announces that the row was
    /// read and waits for the second update; later calls pass straight through.
    async fn pause_first(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.loaded.notify_one();
            let _ = tokio::time::timeout(PAUSE, self.second_done.notified()).await;
        }
    }

    /// Runs `first`, then `second` once `first` has read the row.
    async fn race(&self, first: impl Future<Output = ()>, second: impl Future<Output = ()>) {
        tokio::join!(Box::pin(first), async {
            self.loaded.notified().await;
            Box::pin(second).await;
            self.second_done.notify_one();
        });
    }
}

macro_rules! gated_hooks {
    ($hooks:ident, $model:ident, $new:ident, $update:ident) => {
        #[derive(Clone, Default)]
        pub struct $hooks(Arc<Gate>);

        impl MutationHooks for $hooks {
            type Model = $model;
            type NewModel = $new;
            type UpdateModel = $update;

            async fn before_update(
                &self,
                _ctx: &mut MutationContext,
                _draft: &mut UpdateDraft<$model>,
            ) -> autumn_web::AutumnResult<()> {
                self.0.pause_first().await;
                Ok(())
            }
        }
    };
}

// ── hooks = …, no other option ───────────────────────────────────────────────

diesel::table! {
    test_hooked_lock_plain (id) {
        id -> Int8,
        title -> Text,
        body -> Text,
    }
}

#[autumn_web::model(table = "test_hooked_lock_plain")]
pub struct HookedLockPlain {
    #[id]
    pub id: i64,
    pub title: String,
    pub body: String,
}

gated_hooks!(
    HookedLockPlainHooks,
    HookedLockPlain,
    NewHookedLockPlain,
    UpdateHookedLockPlain
);

#[autumn_web::repository(
    HookedLockPlain,
    table = "test_hooked_lock_plain",
    hooks = HookedLockPlainHooks
)]
pub trait HookedLockPlainRepository {}

// ── hooks = …, versioned ─────────────────────────────────────────────────────

diesel::table! {
    test_hooked_lock_versioned (id) {
        id -> Int8,
        title -> Text,
        body -> Text,
    }
}

#[autumn_web::model(table = "test_hooked_lock_versioned")]
pub struct HookedLockVersioned {
    #[id]
    pub id: i64,
    pub title: String,
    pub body: String,
}

gated_hooks!(
    HookedLockVersionedHooks,
    HookedLockVersioned,
    NewHookedLockVersioned,
    UpdateHookedLockVersioned
);

#[autumn_web::repository(
    HookedLockVersioned,
    table = "test_hooked_lock_versioned",
    hooks = HookedLockVersionedHooks,
    versioned = true
)]
pub trait HookedLockVersionedRepository {}

// ── hooks = …, tenant_scoped ─────────────────────────────────────────────────

diesel::table! {
    test_hooked_lock_tenant (id) {
        id -> Int8,
        title -> Text,
        body -> Text,
        tenant_id -> Text,
    }
}

#[autumn_web::model(table = "test_hooked_lock_tenant")]
pub struct HookedLockTenant {
    #[id]
    pub id: i64,
    pub title: String,
    pub body: String,
    #[allow(deprecated)]
    pub tenant_id: String,
}

gated_hooks!(
    HookedLockTenantHooks,
    HookedLockTenant,
    NewHookedLockTenant,
    UpdateHookedLockTenant
);

#[autumn_web::repository(
    HookedLockTenant,
    table = "test_hooked_lock_tenant",
    hooks = HookedLockTenantHooks,
    tenant_scoped
)]
pub trait HookedLockTenantRepository {}

// ── Setup ────────────────────────────────────────────────────────────────────

async fn setup_pool() -> (
    Pool<AsyncPgConnection>,
    testcontainers::ContainerAsync<Postgres>,
) {
    let container = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");

    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(4).build().expect("pool");

    let mut conn = pool.get().await.expect("conn");
    for ddl in [
        "CREATE TABLE test_hooked_lock_plain \
         (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL)",
        "CREATE TABLE test_hooked_lock_versioned \
         (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL)",
        "CREATE TABLE test_hooked_lock_tenant \
         (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL, \
          tenant_id TEXT NOT NULL)",
        "CREATE TABLE _autumn_version_history (
            id          BIGSERIAL   PRIMARY KEY,
            table_name  TEXT        NOT NULL,
            tenant_id   TEXT,
            record_id   BIGINT      NOT NULL,
            op          TEXT        NOT NULL CHECK (op IN ('insert', 'update', 'delete')),
            actor       TEXT        NOT NULL DEFAULT 'system',
            request_id  TEXT,
            changes     JSONB       NOT NULL DEFAULT '[]',
            recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    ] {
        diesel::sql_query(ddl)
            .execute(&mut conn)
            .await
            .expect("create table");
    }
    (pool, container)
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn hooked_update_keeps_a_concurrent_update_of_another_column() {
    let (pool, _container) = setup_pool().await;
    let gate = Gate::armed();
    let repo = PgHookedLockPlainRepository {
        pool,
        hooks: HookedLockPlainHooks(gate.clone()),
        __autumn_read_route: autumn_web::repository::ReadRoute::Primary,
        __autumn_statement_timeout_ms: None,
        __autumn_slow_threshold: Duration::from_millis(500),
        __autumn_route: None,
    };
    let row = repo
        .save(&NewHookedLockPlain {
            title: "t0".into(),
            body: "b0".into(),
        })
        .await
        .expect("save");

    let title = UpdateHookedLockPlain {
        title: Patch::Set("t1".into()),
        ..Default::default()
    };
    let body = UpdateHookedLockPlain {
        body: Patch::Set("b2".into()),
        ..Default::default()
    };
    gate.race(
        async {
            repo.update(row.id, &title).await.expect("update title");
        },
        async {
            repo.update(row.id, &body).await.expect("update body");
        },
    )
    .await;

    let after = repo.find_by_id(row.id).await.expect("find").expect("row");
    assert_eq!(
        (after.title.as_str(), after.body.as_str()),
        ("t1", "b2"),
        "the first update overwrote the second one's column with its stale read"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn hooked_versioned_update_keeps_a_concurrent_update_of_another_column() {
    let (pool, _container) = setup_pool().await;
    let gate = Gate::armed();
    let repo = PgHookedLockVersionedRepository {
        pool,
        hooks: HookedLockVersionedHooks(gate.clone()),
        __autumn_read_route: autumn_web::repository::ReadRoute::Primary,
        __autumn_statement_timeout_ms: None,
        __autumn_slow_threshold: Duration::from_millis(500),
        __autumn_route: None,
    };
    let row = repo
        .save(&NewHookedLockVersioned {
            title: "t0".into(),
            body: "b0".into(),
        })
        .await
        .expect("save");

    let title = UpdateHookedLockVersioned {
        title: Patch::Set("t1".into()),
        ..Default::default()
    };
    let body = UpdateHookedLockVersioned {
        body: Patch::Set("b2".into()),
        ..Default::default()
    };
    gate.race(
        async {
            repo.update(row.id, &title).await.expect("update title");
        },
        async {
            repo.update(row.id, &body).await.expect("update body");
        },
    )
    .await;

    let after = repo.find_by_id(row.id).await.expect("find").expect("row");
    assert_eq!(
        (after.title.as_str(), after.body.as_str()),
        ("t1", "b2"),
        "the first update overwrote the second one's column with its stale read"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn hooked_tenant_update_keeps_a_concurrent_update_of_another_column() {
    let (pool, _container) = setup_pool().await;
    let gate = Gate::armed();
    let repo = PgHookedLockTenantRepository {
        pool,
        hooks: HookedLockTenantHooks(gate.clone()),
        __autumn_read_route: autumn_web::repository::ReadRoute::Primary,
        __autumn_statement_timeout_ms: None,
        __autumn_slow_threshold: Duration::from_millis(500),
        __autumn_route: None,
        across_tenants: false,
    };
    with_tenant(
        "tenant-a".to_string(),
        Box::pin(async {
            let row = repo
                .save(&NewHookedLockTenant {
                    title: "t0".into(),
                    body: "b0".into(),
                    tenant_id: "tenant-a".into(),
                })
                .await
                .expect("save");

            let title = UpdateHookedLockTenant {
                title: Patch::Set("t1".into()),
                ..Default::default()
            };
            let body = UpdateHookedLockTenant {
                body: Patch::Set("b2".into()),
                ..Default::default()
            };
            gate.race(
                async {
                    repo.update(row.id, &title).await.expect("update title");
                },
                async {
                    repo.update(row.id, &body).await.expect("update body");
                },
            )
            .await;

            let after = repo.find_by_id(row.id).await.expect("find").expect("row");
            assert_eq!(
                (after.title.as_str(), after.body.as_str()),
                ("t1", "b2"),
                "the first update overwrote the second one's column with its stale read"
            );
        }),
    )
    .await;
}
