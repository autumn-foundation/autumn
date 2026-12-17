//! Postgres-backed integration tests for `PgExperimentStore`.
//!
//! **Requires Docker** to be running.

#![cfg(feature = "db")]

use std::sync::Arc;
use std::time::Duration;

use autumn_web::experiments::pg::PgExperimentStore;
use autumn_web::experiments::{
    Assignment, ExperimentConfig, ExperimentState, ExperimentStore, VariantConfig,
};
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

const MIGRATION_SQL: &str =
    include_str!("../../migrations/20260530300000_create_experiments/up.sql");

async fn setup_pg_store() -> (
    PgExperimentStore,
    String,
    testcontainers::ContainerAsync<Postgres>,
) {
    let container = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres container");

    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");

    // Run the migration on a synchronous connection.
    let mut conn = PgConnection::establish(&url).expect("db connection");
    conn.batch_execute(MIGRATION_SQL).expect("migration");

    let store = PgExperimentStore::with_cache_ttl(&url, Duration::ZERO);
    (store, url, container)
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_upsert_and_assign() {
    let (store, _url, _c) = setup_pg_store().await;
    let config = ExperimentConfig {
        name: "test_exp".to_string(),
        description: Some("my test exp".to_string()),
        state: ExperimentState::Running,
        variants: vec![
            VariantConfig {
                name: "control".to_string(),
                weight: 50,
            },
            VariantConfig {
                name: "treatment".to_string(),
                weight: 50,
            },
        ],
        winner: None,
        exclusion_group: None,
        updated_at_secs: 0,
    };

    store.upsert(config).unwrap();

    let fetched = store.get("test_exp").unwrap().unwrap();
    assert_eq!(fetched.name, "test_exp");
    assert_eq!(fetched.variants.len(), 2);

    // Record an assignment
    let assignment = Assignment {
        experiment: "test_exp".to_string(),
        actor: "user_1".to_string(),
        variant: "treatment".to_string(),
        is_override: false,
        assigned_at_secs: 0,
    };
    store.record_assignment(assignment).unwrap();

    let retrieved = store.get_assignment("test_exp", "user_1").unwrap().unwrap();
    assert_eq!(retrieved.variant, "treatment");
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_rejects_deleting_variant_with_active_assignments() {
    let (store, _url, _c) = setup_pg_store().await;
    let config = ExperimentConfig {
        name: "test_exp".to_string(),
        description: None,
        state: ExperimentState::Running,
        variants: vec![
            VariantConfig {
                name: "control".to_string(),
                weight: 50,
            },
            VariantConfig {
                name: "treatment".to_string(),
                weight: 50,
            },
        ],
        winner: None,
        exclusion_group: None,
        updated_at_secs: 0,
    };

    store.upsert(config.clone()).unwrap();

    // Record an assignment for "treatment"
    let assignment = Assignment {
        experiment: "test_exp".to_string(),
        actor: "user_1".to_string(),
        variant: "treatment".to_string(),
        is_override: false,
        assigned_at_secs: 0,
    };
    store.record_assignment(assignment).unwrap();

    // Now attempt to upsert, deleting "treatment"
    let mut new_config = config;
    new_config.variants = vec![VariantConfig {
        name: "control".to_string(),
        weight: 100,
    }];

    let res = store.upsert(new_config);
    assert!(
        res.is_err(),
        "expected upsert to fail because 'treatment' has active assignments"
    );
    let err_msg = res.unwrap_err().to_string();
    assert!(
        err_msg.contains("treatment") || err_msg.contains("active assignments"),
        "expected error to mention treatment, got: {err_msg}"
    );
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_query_level_variant_deletion_check_atomic() {
    let (store, url, _c) = setup_pg_store().await;
    let config = ExperimentConfig {
        name: "test_exp".to_string(),
        description: None,
        state: ExperimentState::Running,
        variants: vec![
            VariantConfig {
                name: "control".to_string(),
                weight: 50,
            },
            VariantConfig {
                name: "treatment".to_string(),
                weight: 50,
            },
        ],
        winner: None,
        exclusion_group: None,
        updated_at_secs: 0,
    };

    store.upsert(config).unwrap();

    // Record an assignment for "treatment"
    let assignment = Assignment {
        experiment: "test_exp".to_string(),
        actor: "user_1".to_string(),
        variant: "treatment".to_string(),
        is_override: false,
        assigned_at_secs: 0,
    };
    store.record_assignment(assignment).unwrap();

    // Now execute the SQL query directly, bypassing the Rust-level pre-check.
    // We try to upsert deleting "treatment", which should affect 0 rows.
    let mut conn = PgConnection::establish(&url).unwrap();
    let state_str = ExperimentState::Running.to_string();
    let new_variants = vec![VariantConfig {
        name: "control".to_string(),
        weight: 100,
    }];
    let variants_json = serde_json::to_string(&new_variants).unwrap();

    let rows_affected = diesel::sql_query(
        "WITH upserted AS ( \
             INSERT INTO autumn_experiments \
                 (name, description, state, variants, winner, exclusion_group) \
             VALUES ($1, $2, $3::autumn_experiment_state, $4::jsonb, $5, $6) \
             ON CONFLICT (name) DO UPDATE SET \
                 description = EXCLUDED.description, \
                 state = EXCLUDED.state, \
                 variants = EXCLUDED.variants, \
                 winner = EXCLUDED.winner, \
                 exclusion_group = EXCLUDED.exclusion_group, \
                 updated_at = NOW() \
             WHERE NOT EXISTS ( \
                 SELECT 1 FROM autumn_experiment_assignments a \
                 WHERE a.experiment = EXCLUDED.name \
                   AND a.variant NOT IN ( \
                       SELECT x.name FROM jsonb_to_recordset(EXCLUDED.variants) AS x(name text) \
                   ) \
             ) \
             RETURNING name, (xmax = 0) AS is_insert \
         ) \
         INSERT INTO autumn_experiment_changes (experiment, mutation, actor) \
         SELECT name, CASE WHEN is_insert THEN 'created' ELSE 'updated' END, NULL FROM upserted",
    )
    .bind::<diesel::sql_types::Text, _>("test_exp")
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(None::<String>)
    .bind::<diesel::sql_types::Text, _>(&state_str)
    .bind::<diesel::sql_types::Text, _>(&variants_json)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(None::<String>)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(None::<String>)
    .execute(&mut conn)
    .unwrap();

    assert_eq!(
        rows_affected, 0,
        "Expected 0 rows affected because the UPDATE check should have failed"
    );
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_set_variants_rejects_deleting_variant_with_active_assignments() {
    let (store, _url, _c) = setup_pg_store().await;
    let config = ExperimentConfig {
        name: "test_exp".to_string(),
        description: None,
        state: ExperimentState::Running,
        variants: vec![
            VariantConfig {
                name: "control".to_string(),
                weight: 50,
            },
            VariantConfig {
                name: "treatment".to_string(),
                weight: 50,
            },
        ],
        winner: None,
        exclusion_group: None,
        updated_at_secs: 0,
    };

    store.upsert(config).unwrap();

    // Record an assignment for "treatment"
    let assignment = Assignment {
        experiment: "test_exp".to_string(),
        actor: "user_1".to_string(),
        variant: "treatment".to_string(),
        is_override: false,
        assigned_at_secs: 0,
    };
    store.record_assignment(assignment).unwrap();

    // Now attempt to set_variants, deleting "treatment"
    let new_variants = vec![VariantConfig {
        name: "control".to_string(),
        weight: 100,
    }];

    let res = store.set_variants("test_exp", new_variants, None);
    assert!(
        res.is_err(),
        "expected set_variants to fail because 'treatment' has active assignments"
    );
    let err_msg = res.unwrap_err().to_string();
    assert!(
        err_msg.contains("treatment") || err_msg.contains("active assignments"),
        "expected error to mention treatment, got: {err_msg}"
    );
}

fn running(name: &str) -> ExperimentConfig {
    let mut config = ExperimentConfig::new(
        name,
        vec![
            VariantConfig::new("control", 50),
            VariantConfig::new("treatment", 50),
        ],
    );
    config.state = ExperimentState::Running;
    config
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_serves_last_known_config_when_the_database_stops() {
    let (store, _url, container) = setup_pg_store().await;
    store.upsert(running("exp")).unwrap();
    assert!(store.get("exp").unwrap().is_some());

    container.stop().await.expect("stop postgres");
    // A refresh now fails. The snapshot keeps the config as it was.
    assert!(store.refresh().is_err());
    assert!(store.refresh_errors() >= 1);
    let kept = store.get("exp").unwrap().expect("last-known config");
    assert_eq!(kept.state, ExperimentState::Running);
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_sees_a_remote_write_after_refresh() {
    let (writer, _url, _c) = setup_pg_store().await;
    let reader = writer.clone(); // A clone has its own snapshot, like a replica.
    reader.refresh().unwrap();
    assert!(reader.get("remote").unwrap().is_none());

    writer.upsert(running("remote")).unwrap();
    reader.refresh().unwrap();
    assert!(reader.get("remote").unwrap().is_some());
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_writes_reach_the_next_get() {
    let (store, _url, _c) = setup_pg_store().await;
    store.upsert(running("exp")).unwrap();

    store
        .set_variants("exp", vec![VariantConfig::new("control", 100)], Some("ops"))
        .unwrap();
    assert_eq!(store.get("exp").unwrap().unwrap().variants.len(), 1);

    store
        .set_state("exp", ExperimentState::Concluded, Some("control"))
        .unwrap();
    let concluded = store.get("exp").unwrap().unwrap();
    assert_eq!(concluded.state, ExperimentState::Concluded);
    assert_eq!(concluded.winner.as_deref(), Some("control"));

    store.set_override("exp", "user_1", "control").unwrap();
    assert_eq!(
        store.get_override("exp", "user_1").unwrap().as_deref(),
        Some("control")
    );
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(!store.history("exp", 10).unwrap().is_empty());
    assert!(
        !store
            .has_assignment_in_group("user_1", "none", "exp")
            .unwrap()
    );
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_reloads_on_a_new_connection_when_the_kept_one_died() {
    let (store, url, _c) = setup_pg_store().await;
    store.refresh().unwrap(); // Keeps the refresh connection.

    let mut admin = PgConnection::establish(&url).expect("admin connection");
    admin
        .batch_execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE pid <> pg_backend_pid() AND datname = current_database()",
        )
        .expect("terminate other sessions");

    store.refresh().expect("retry on a new connection");
    assert_eq!(store.refresh_errors(), 0);
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_poll_listener_picks_up_a_remote_write() {
    let (writer, _url, _c) = setup_pg_store().await;
    let reader = Arc::new(writer.clone());
    reader.refresh().unwrap();
    let _listener =
        PgExperimentStore::spawn_poll_listener(Arc::clone(&reader), Duration::from_millis(50));

    writer.upsert(running("polled")).unwrap();
    for _ in 0..200 {
        if reader.get("polled").unwrap().is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the poll listener did not refresh the reader");
}

fn assignment(experiment: &str, actor: &str, variant: &str, is_override: bool) -> Assignment {
    Assignment {
        experiment: experiment.to_owned(),
        actor: actor.to_owned(),
        variant: variant.to_owned(),
        is_override,
        assigned_at_secs: 0,
    }
}

#[derive(QueryableByName)]
struct Pid {
    #[diesel(sql_type = diesel::sql_types::Integer)]
    pid: i32,
}

/// Backends on this database other than `admin` and `except`, oldest first.
fn other_backends(admin: &mut PgConnection, except: &[i32]) -> Vec<i32> {
    diesel::sql_query(
        "SELECT pid FROM pg_stat_activity \
         WHERE datname = current_database() AND backend_type = 'client backend' \
           AND pid <> pg_backend_pid() \
         ORDER BY backend_start, pid",
    )
    .load::<Pid>(admin)
    .expect("read pg_stat_activity")
    .into_iter()
    .map(|row| row.pid)
    .filter(|pid| !except.contains(pid))
    .collect()
}

/// `other_backends` once it stops changing: a closed connection's backend
/// leaves `pg_stat_activity` a moment after the client hangs up.
fn settled_backends(admin: &mut PgConnection, except: &[i32]) -> Vec<i32> {
    let mut last = other_backends(admin, except);
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        let now = other_backends(admin, except);
        if now == last {
            return now;
        }
        last = now;
    }
    last
}

/// The store, an admin connection, and the pid of the store's refresh
/// connection (kept after `upsert`), which the per-actor tests leave out.
async fn store_with_running_experiments() -> (
    PgExperimentStore,
    PgConnection,
    Vec<i32>,
    String,
    testcontainers::ContainerAsync<Postgres>,
) {
    let (store, url, container) = setup_pg_store().await;
    store.upsert(running("exp")).unwrap();
    let mut grouped = running("grouped");
    grouped.exclusion_group = Some("checkout".to_owned());
    store.upsert(grouped).unwrap();
    let mut admin = PgConnection::establish(&url).expect("admin connection");
    let refresh = settled_backends(&mut admin, &[]);
    assert_eq!(refresh.len(), 1, "only the refresh connection is open");
    (store, admin, refresh, url, container)
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_per_actor_calls_reuse_one_connection() {
    let (store, mut admin, refresh, _url, _c) = store_with_running_experiments().await;

    store.get_override("exp", "user:1").unwrap();
    let kept = settled_backends(&mut admin, &refresh);
    assert_eq!(kept.len(), 1, "the first call keeps its connection");

    for i in 0..10 {
        let actor = format!("user:{i}");
        assert_eq!(store.get_override("exp", &actor).unwrap(), None);
        assert!(store.get_assignment("exp", &actor).unwrap().is_none());
        assert!(
            !store
                .has_assignment_in_group(&actor, "checkout", "exp")
                .unwrap()
        );
        let variant = store
            .record_assignment(assignment("grouped", &actor, "control", false))
            .unwrap();
        assert_eq!(variant, "control");
        assert_eq!(
            store
                .get_assignment("grouped", &actor)
                .unwrap()
                .unwrap()
                .variant,
            "control"
        );
    }

    assert_eq!(
        settled_backends(&mut admin, &refresh),
        kept,
        "every later call ran on the same backend"
    );
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_per_actor_call_retries_when_the_kept_connection_died() {
    let (store, mut admin, refresh, _url, _c) = store_with_running_experiments().await;
    store
        .record_assignment(assignment("exp", "user:1", "treatment", false))
        .unwrap();
    let kept = settled_backends(&mut admin, &refresh);
    assert_eq!(kept.len(), 1);

    admin
        .batch_execute(&format!("SELECT pg_terminate_backend({})", kept[0]))
        .expect("terminate the kept connection");
    let _ = settled_backends(&mut admin, &refresh);

    let found = store
        .get_assignment("exp", "user:1")
        .expect("retry on a new connection")
        .expect("the assignment survives");
    assert_eq!(found.variant, "treatment");
    let now = settled_backends(&mut admin, &refresh);
    assert_eq!(now.len(), 1);
    assert_ne!(now, kept, "the dead connection was replaced");

    // A write retries the same way, and keeps the first write.
    admin
        .batch_execute(&format!("SELECT pg_terminate_backend({})", now[0]))
        .expect("terminate the kept connection");
    let _ = settled_backends(&mut admin, &refresh);
    let variant = store
        .record_assignment(assignment("exp", "user:1", "control", false))
        .expect("retry on a new connection");
    assert_eq!(variant, "treatment");
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_closes_a_connection_after_a_query_error() {
    let (store, mut admin, refresh, _url, _c) = store_with_running_experiments().await;
    store.get_override("exp", "user:1").unwrap();
    assert_eq!(settled_backends(&mut admin, &refresh).len(), 1);

    admin
        .batch_execute("ALTER TABLE autumn_experiment_overrides RENAME TO moved_overrides")
        .expect("hide the overrides table");
    // Fails on the kept connection, then on a new one: neither is kept.
    assert!(store.get_override("exp", "user:1").is_err());
    assert!(store.get_override("exp", "user:1").is_err());
    assert!(settled_backends(&mut admin, &refresh).is_empty());

    admin
        .batch_execute("ALTER TABLE moved_overrides RENAME TO autumn_experiment_overrides")
        .expect("restore the overrides table");
    assert_eq!(store.get_override("exp", "user:1").unwrap(), None);
    assert_eq!(settled_backends(&mut admin, &refresh).len(), 1);
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pg_store_keeps_at_most_four_idle_connections() {
    let (store, mut admin, refresh, _url, _c) = store_with_running_experiments().await;
    let store = Arc::new(store);

    // Hold the actor's assignment lock, so six concurrent assignments each
    // block on their own connection.
    admin
        .batch_execute("SELECT pg_advisory_lock(hashtext('user:1'))")
        .expect("take the actor lock");
    let calls: Vec<_> = (0..6)
        .map(|_| {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                store.record_assignment(assignment("exp", "user:1", "control", false))
            })
        })
        .collect();
    for _ in 0..200 {
        let waiting = diesel::sql_query(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
        )
        .load::<Pid>(&mut admin)
        .expect("read pg_locks")
        .len();
        if waiting == 6 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(other_backends(&mut admin, &refresh).len(), 6);
    admin
        .batch_execute("SELECT pg_advisory_unlock(hashtext('user:1'))")
        .expect("release the actor lock");
    for call in calls {
        assert_eq!(call.join().unwrap().unwrap(), "control");
    }

    assert_eq!(settled_backends(&mut admin, &refresh).len(), 4);
}

// ── Connection budget under anonymous traffic ────────────────────────────────

#[autumn_web::get("/landing")]
async fn landing(experiments: autumn_web::experiments::Experiments) -> String {
    experiments
        .assign_async("exp")
        .await
        .unwrap_or_else(|_| "fallback".to_owned())
}

/// Backends on this database that wait on a lock.
fn lock_waiters(admin: &mut PgConnection) -> i64 {
    #[derive(QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }
    diesel::sql_query(
        "SELECT count(*) AS n FROM pg_stat_activity \
         WHERE datname = current_database() AND wait_event_type = 'Lock'",
    )
    .get_result::<Count>(admin)
    .expect("read pg_stat_activity")
    .n
}

/// Attacker: anyone on the internet, no account, no session.
/// Defender: an app that runs an A/B test on a public page, as the
/// experiments guide shows: the `Experiments` extractor on a
/// `PgExperimentStore`, with an actor per anonymous session.
/// Flag: the app's Postgres connection slots. Each per-actor store call ran
/// on its own new connection when none was idle, outside the app's pool, so
/// N visitors in flight held N backends. A burst larger than
/// `max_connections` left the app's own pool, its jobs and every other
/// client of that database unable to connect.
///
/// The test makes each visitor's first query wait on a table lock, so every
/// request in flight holds its connection, then counts the waiting backends.
/// The store must stay within its own budget (8) however many visitors
/// arrive; the rest wait for a free connection and still get a variant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn anonymous_visitors_cannot_open_a_postgres_backend_each() {
    const VISITORS: usize = 32;
    const STORE_CONNECTION_BUDGET: i64 = 8;

    let (store, mut admin, _refresh, url, _c) = store_with_running_experiments().await;
    let service = autumn_web::experiments::ExperimentService::new(Arc::new(store));
    let client = autumn_web::test::TestApp::new()
        .routes(autumn_web::routes![landing])
        .state_initializer(move |state| state.insert_extension(service))
        .build();

    let mut locker = PgConnection::establish(&url).expect("locker connection");
    locker
        .batch_execute("BEGIN; LOCK TABLE autumn_experiment_overrides IN ACCESS EXCLUSIVE MODE")
        .expect("lock the overrides table");

    let visits: Vec<_> = (0..VISITORS)
        .map(|_| {
            let request = client.get("/landing");
            tokio::spawn(async move { request.send().await })
        })
        .collect();

    // Wait until the number of blocked backends stops growing.
    let mut peak = 0;
    let mut steady = 0;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = lock_waiters(&mut admin);
        if now > peak {
            peak = now;
            steady = 0;
        } else {
            steady += 1;
        }
        if peak == VISITORS as i64 || steady >= 20 {
            break;
        }
    }

    locker.batch_execute("COMMIT").expect("release the lock");
    for visit in visits {
        let response = visit.await.expect("visit task");
        response.assert_ok();
        let variant = response.text();
        assert!(
            variant == "control" || variant == "treatment",
            "every visitor still gets a variant, got {variant:?}"
        );
    }

    assert!(
        peak <= STORE_CONNECTION_BUDGET,
        "{VISITORS} anonymous visitors held {peak} Postgres backends at once; \
         the store must stay within {STORE_CONNECTION_BUDGET}"
    );
}
