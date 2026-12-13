//! Postgres conformance for `PgSyncBackend` — the same shared suite the
//! in-memory backend passes, against real shadow tables.
//!
//! **Requires Docker** to be running. CI runs it in the Docker-dependent
//! step of the Linux test job (`-- --ignored offline_sync_pg`); it is also
//! runnable manually wherever Docker is available.
//!
//! Note on concurrency: this suite is a sequential script, so it cannot
//! observe the races the backend guards against — (1) sequence versions
//! committing out of order, letting a READ COMMITTED pull skip an
//! in-flight lower version forever, and (2) concurrent first-inserts of
//! one pk bypassing the conflict resolver because `SELECT … FOR UPDATE`
//! locks nothing for absent rows (both closed by `apply_push`'s
//! `pg_advisory_xact_lock`), nor (3) a `gc_tombstones` committing between
//! a pull's horizon read and its row scan, which would let a client
//! advance past GC'd deletions it never saw (closed by running the pull
//! at READ ONLY REPEATABLE READ — one MVCC snapshot for both reads).
//! Race (3) in particular cannot be forced deterministically through the
//! `SyncBackend` trait: `pull_since` is one opaque call with no hook to
//! pause between its two statements, and reproducing the SQL outside the
//! backend would test a copy rather than the code. The guarantees are
//! encoded (and documented) at the lock/isolation sites in
//! `crates/autumn-web/src/sync/server.rs`; the suite still pins the *sequential*
//! semantics those races would corrupt (clean version prefixes on pull,
//! resolver engagement for base-version-0 pushes onto existing pks, and
//! the pull/GC horizon cases of the shared conformance script).

#![cfg(feature = "offline-sync")]

use autumn_web::sync::PgSyncBackend;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_backend_passes_conformance() {
    let container = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");

    let backend = PgSyncBackend::new(url);
    backend.ensure_schema().expect("ensure schema");
    // The DDL is CREATE-IF-NOT-EXISTS all the way down.
    backend
        .ensure_schema()
        .expect("ensure schema twice (idempotent)");

    tokio::task::spawn_blocking(move || {
        super::offline_sync_conformance::run_backend_conformance(&backend);
    })
    .await
    .expect("conformance suite");
}

/// `gc_tombstones` reads `deleted AND version <= $1` across every scope
/// while it holds the push lock. `ensure_schema` creates a partial index on
/// tombstones for that: at once on a new table, and with a background
/// `CREATE INDEX CONCURRENTLY` on a table an earlier release made without
/// it. The sweep must plan on it and still drop exactly the tombstones at or
/// below the bound.
#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_tombstone_index_backs_the_gc_sweep() {
    use autumn_web::sync::SyncBackend as _;
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    #[derive(QueryableByName)]
    struct Valid {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        valid: bool,
    }
    #[derive(QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }
    fn index_valid(conn: &mut PgConnection) -> Option<bool> {
        diesel::sql_query(
            "SELECT indisvalid AS valid FROM pg_index \
             WHERE indexrelid = to_regclass('autumn_sync_rows_tombstone_version_idx')",
        )
        .get_result::<Valid>(conn)
        .optional()
        .expect("read pg_index")
        .map(|row| row.valid)
    }

    let container = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");

    tokio::task::spawn_blocking(move || {
        let backend = PgSyncBackend::new(url.clone());
        backend.ensure_schema().expect("ensure schema");
        let mut conn = PgConnection::establish(&url).expect("db connection");
        assert_eq!(
            index_valid(&mut conn),
            Some(true),
            "a new table gets the tombstone index before ensure_schema returns"
        );

        ensure_schema_does_not_wait_on_an_index_build(&url);

        // A table from an earlier release: no tombstone index (nor, older still, a
        // pull index), rows already in it.
        conn.batch_execute(
            "DROP INDEX autumn_sync_rows_tombstone_version_idx;
             DROP INDEX autumn_sync_rows_scope_version_idx;
             INSERT INTO autumn_sync_rows
               (scope, collection, pk, payload, version, deleted, updated_at, created_version)
             SELECT 'tenant-' || (g % 20), 'notes', 'pk-' || g,
                    CASE WHEN g % 10 = 0 THEN NULL
                         ELSE jsonb_build_object('body', repeat(md5(g::text), 12)) END,
                    g, g % 10 = 0, now(), g
             FROM generate_series(1, 5000) g;
             ANALYZE autumn_sync_rows;",
        )
        .expect("seed an index-less table");
        assert_eq!(index_valid(&mut conn), None);

        backend
            .ensure_schema()
            .expect("ensure schema on an existing table");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while index_valid(&mut conn) != Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "the background build never produced a valid tombstone index"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        let pull_index = diesel::sql_query(
            "SELECT to_regclass('autumn_sync_rows_scope_version_idx') IS NOT NULL AS valid",
        )
        .get_result::<Valid>(&mut conn)
        .expect("probe the pull index")
        .valid;
        assert!(
            pull_index,
            "a missing pull index is recreated on an existing table"
        );

        assert_sweep_plans_on_the_tombstone_index(&mut conn);

        let removed = backend.gc_tombstones(100).expect("gc_tombstones");
        assert_eq!(removed, 10, "versions 10, 20, ..., 100 are the tombstones");
        let left = diesel::sql_query("SELECT count(*) AS n FROM autumn_sync_rows")
            .get_result::<Count>(&mut conn)
            .expect("count rows")
            .n;
        assert_eq!(left, 4990, "live rows and later tombstones survive");
    })
    .await
    .expect("tombstone index test");
}

/// Another replica's `CREATE INDEX CONCURRENTLY` holds `SHARE UPDATE
/// EXCLUSIVE` on the table. With both indexes present, `ensure_schema` must
/// not queue a `SHARE` lock behind it: pushes would then queue behind that.
fn ensure_schema_does_not_wait_on_an_index_build(url: &str) {
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    let mut builder = PgConnection::establish(url).expect("second connection");
    builder
        .batch_execute("BEGIN; LOCK TABLE autumn_sync_rows IN SHARE UPDATE EXCLUSIVE MODE;")
        .expect("hold the build's lock");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let replica = PgSyncBackend::new(url);
    std::thread::spawn(move || {
        let _ = done_tx.send(replica.ensure_schema());
    });
    let second = done_rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("ensure_schema waited on the index build's lock");
    second.expect("ensure schema while a build runs");
    builder.batch_execute("ROLLBACK").expect("release the lock");
}

/// The sweep's plan, for a selective bound, reads the tombstone index.
fn assert_sweep_plans_on_the_tombstone_index(conn: &mut diesel::PgConnection) {
    use diesel::prelude::*;

    #[derive(QueryableByName)]
    struct PlanLine {
        #[diesel(sql_type = diesel::sql_types::Text)]
        #[diesel(column_name = "QUERY PLAN")]
        line: String,
    }
    let plan: Vec<String> = diesel::sql_query(
        "EXPLAIN (COSTS OFF) DELETE FROM autumn_sync_rows \
         WHERE deleted AND version <= 100 RETURNING scope, version",
    )
    .load::<PlanLine>(conn)
    .expect("explain the sweep")
    .into_iter()
    .map(|row| row.line)
    .collect();
    assert!(
        plan.iter()
            .any(|line| line.contains("autumn_sync_rows_tombstone_version_idx")),
        "the sweep must read the tombstone index, got:\n{}",
        plan.join("\n")
    );
}

/// An app role that may use the sync tables but does not own them cannot
/// build the tombstone index. `ensure_schema` still succeeds (the build
/// failure is a warning on the background thread), no index appears, and
/// the sweep keeps working on a full scan.
#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_tombstone_index_build_failure_keeps_sync_working() {
    use autumn_web::sync::SyncBackend as _;
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    #[derive(QueryableByName)]
    struct Present {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        present: bool,
    }

    let container = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let owner_url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let app_url = format!("postgres://sync_app:sync_app@{host}:{port}/postgres");

    tokio::task::spawn_blocking(move || {
        PgSyncBackend::new(owner_url.clone())
            .ensure_schema()
            .expect("owner creates the schema");
        let mut owner = PgConnection::establish(&owner_url).expect("owner connection");
        owner
            .batch_execute(
                "DROP INDEX autumn_sync_rows_tombstone_version_idx;
                 CREATE ROLE sync_app LOGIN PASSWORD 'sync_app';
                 GRANT SELECT, INSERT, UPDATE, DELETE
                   ON autumn_sync_rows, autumn_sync_applied, autumn_sync_horizons TO sync_app;
                 GRANT USAGE, SELECT ON SEQUENCE autumn_sync_version_seq TO sync_app;
                 INSERT INTO autumn_sync_rows
                   (scope, collection, pk, payload, version, deleted, updated_at, created_version)
                 SELECT 'tenant-' || (g % 3), 'notes', 'pk-' || g, NULL, g, g % 2 = 0, now(), g
                 FROM generate_series(1, 20) g;",
            )
            .expect("seed an index-less table and an app role");

        let app = PgSyncBackend::new(app_url);
        app.ensure_schema()
            .expect("a failed index build must not fail ensure_schema");
        // The build runs on its own thread; give it time to fail.
        std::thread::sleep(std::time::Duration::from_secs(3));
        let present = diesel::sql_query(
            "SELECT to_regclass('autumn_sync_rows_tombstone_version_idx') IS NOT NULL AS present",
        )
        .get_result::<Present>(&mut owner)
        .expect("probe the index")
        .present;
        assert!(
            !present,
            "a role that does not own the table cannot build the index"
        );

        assert_eq!(
            app.gc_tombstones(10).expect("the sweep still runs"),
            5,
            "versions 2, 4, ..., 10 are the tombstones"
        );
    })
    .await
    .expect("index build failure test");
}
