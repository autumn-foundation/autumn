#![allow(
    unused_imports,
    reason = "these imports stand in for the `use super::*` glob of one file; a feature set that compiles a test out leaves its import unused"
)]

use super::boot::run_state_initializers;
#[cfg(feature = "db")]
use super::database::{
    ConnectionBudget, RepositoryCommitHookQueueMigrationMode, connection_budget,
    connection_budget_warnings, setup_database,
};
#[cfg(feature = "sqlite")]
use super::database::{
    fleet_control_target_identified, migrate_fleet_or_exit, start_fleet_replication,
    start_fleet_runtime,
};

use super::*;

/// A slot fleet at `max_open = 64`, `pool_size = 2`, beside a control
/// database with 10 connections: 138 connections, 65 databases.
fn sqlite_budget_fixture(tmp: &std::path::Path) -> ConnectionBudget {
    let fleet = crate::db::fleet::DatabaseFleet::builder(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Slot,
        root: tmp.join("fleet").display().to_string(),
        path: None,
        max_open: 64,
        max_resident_bytes: 0,
        pool_size: 2,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    })
    .build()
    .expect("fleet builds");
    let control = crate::config::DatabaseConfig {
        primary_url: Some(format!("sqlite://{}", tmp.join("control.db").display())),
        pool_size: 10,
        ..Default::default()
    };
    let topology = crate::db::create_topology(&control)
        .expect("topology builds")
        .expect("url configured");
    let shards = crate::sharding::ShardSet::from_fleet(fleet, topology.primary().clone());
    connection_budget(Some(&topology), Some(&shards))
}

#[test]
fn sqlite_boot_budget_counts_the_fleet_and_the_control_database() {
    let tmp = tempfile::tempdir().unwrap();
    let budget = sqlite_budget_fixture(tmp.path());
    let control = budget.total - 128;
    assert_eq!(
        budget.backend,
        crate::config::ConnectionBackend::Sqlite { databases: 65 }
    );
    assert!(control >= 1, "the control pool counts: {budget:?}");
}

#[test]
fn sqlite_boot_warns_on_connections_and_on_open_files() {
    let tmp = tempfile::tempdir().unwrap();
    let budget = sqlite_budget_fixture(tmp.path());
    let warnings = connection_budget_warnings(&budget, 100, Some(256));
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("connections"), "{warnings:?}");
    assert!(warnings[1].contains("limit of 256"), "{warnings:?}");
    // A high limit leaves only the connection warning; 0 silences both.
    assert_eq!(
        connection_budget_warnings(&budget, 100, Some(100_000)).len(),
        1
    );
    assert!(connection_budget_warnings(&budget, 0, Some(256)).is_empty());
}

async fn table_exists(db: &crate::db::fleet::FleetDatabase, table: &str) -> bool {
    use diesel_async::RunQueryDsl as _;
    #[derive(diesel::QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }
    let mut conn = db.pool().get().await.unwrap();
    diesel::sql_query("SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = ?")
        .bind::<diesel::sql_types::Text, _>(table)
        .get_result::<Count>(&mut *conn)
        .await
        .unwrap()
        .n
        == 1
}

/// A symlinked fleet root that resolves to the control database's
/// directory passes the lexical config check, so boot compares the
/// canonical paths: tenant `control` must never open the control database.
#[cfg(unix)]
#[test]
#[allow(
    clippy::literal_string_with_formatting_args,
    reason = "fleet path templates use {placeholders}"
)]
fn boot_refuses_a_fleet_root_that_aliases_the_control_database() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let link = tmp.path().join("fleet-link");
    std::os::unix::fs::symlink(&data, &link).unwrap();
    let mut config = AutumnConfig {
        profile: Some("dev".into()),
        ..AutumnConfig::default()
    };
    config.database.url = Some(format!("sqlite://{}", data.join("control.db").display()));
    config.database.fleet = Some(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Tenant,
        root: link.display().to_string(),
        path: Some("{tenant}.db".to_owned()),
        max_open: 4,
        max_resident_bytes: 0,
        pool_size: 1,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    });
    config
        .database
        .validate()
        .expect("lexically, the paths differ");
    let Err(err) = crate::db::fleet::build_for_app(&config, None, &Arc::new(Vec::new())) else {
        panic!("a fleet root aliasing the control database must be refused");
    };
    assert!(err.contains("control database"), "{err}");
}

/// A custom pool provider can resolve the control database at runtime
/// (the topology's `migration_url`). That target is checked too: config
/// pointing outside the root does not let a resolved control file inside
/// it through.
#[test]
#[allow(
    clippy::literal_string_with_formatting_args,
    reason = "fleet path templates use {placeholders}"
)]
fn boot_refuses_a_provider_resolved_control_database_inside_the_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("fleet");
    std::fs::create_dir(&root).unwrap();
    let mut config = AutumnConfig {
        profile: Some("dev".into()),
        ..AutumnConfig::default()
    };
    config.database.url = Some(format!(
        "sqlite://{}",
        tmp.path().join("control.db").display()
    ));
    config.database.fleet = Some(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Tenant,
        root: root.display().to_string(),
        path: Some("{tenant}.db".to_owned()),
        max_open: 4,
        max_resident_bytes: 0,
        pool_size: 1,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    });
    let resolved = format!("sqlite://{}", root.join("control.db").display());
    let Err(err) = crate::db::fleet::build_for_app(&config, Some(&resolved), &Arc::new(Vec::new()))
    else {
        panic!("a resolved control database inside the root must be refused");
    };
    assert!(err.contains("control database"), "{err}");
    crate::db::fleet::build_for_app(&config, None, &Arc::new(Vec::new()))
        .expect("the configured control database is outside the root");
}

/// A scoped set reaches only its databases: a control set never reaches
/// a fleet file, and a shard set never reaches the control database.
#[cfg(feature = "sqlite")]
#[tokio::test]
#[allow(
    clippy::literal_string_with_formatting_args,
    reason = "fleet path templates use {placeholders}"
)]
async fn scoped_migration_sets_reach_only_their_databases() {
    use crate::migrate::MigrationScope;
    const CONTROL: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_control_migrations");
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");

    let tmp = tempfile::tempdir().unwrap();
    let control = tmp.path().join("control.db");
    let mut config = AutumnConfig {
        profile: Some("dev".into()),
        ..AutumnConfig::default()
    };
    config.database.url = Some(format!("sqlite://{}", control.display()));
    config.database.fleet = Some(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Tenant,
        root: tmp.path().join("fleet").display().to_string(),
        path: Some("{tenant}.db".to_owned()),
        max_open: 4,
        max_resident_bytes: 0,
        pool_size: 1,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    });
    let database = setup_database(
        &config,
        vec![
            ("app", CONTROL, MigrationScope::Control, None),
            ("app", SHARDS, MigrationScope::Shards, None),
        ],
        None,
        None,
        None,
        false,
        RepositoryCommitHookQueueMigrationMode::Runtime,
    )
    .await
    .expect("the database sets up");
    let fleet = database
        .shards
        .as_ref()
        .and_then(|shards| shards.fleet())
        .expect("a fleet")
        .clone();
    let key = fleet.key_for("acme").unwrap();
    fleet.provision(&key).await.unwrap();

    let control_tables = tables(&control);
    assert!(control_tables.contains(&"scope_control_rows".to_owned()));
    assert!(!control_tables.contains(&"scope_shard_rows".to_owned()));
    let tenant_tables = tables(&fleet.path_of(&key));
    assert!(tenant_tables.contains(&"scope_shard_rows".to_owned()));
    assert!(!tenant_tables.contains(&"scope_control_rows".to_owned()));
    fleet.close_all().await;
}

/// The table names of one `SQLite` file.
fn tables(path: &std::path::Path) -> Vec<String> {
    use diesel::{Connection as _, RunQueryDsl as _};
    #[derive(diesel::QueryableByName)]
    struct Name {
        #[diesel(sql_type = diesel::sql_types::Text)]
        name: String,
    }
    let mut conn = diesel::SqliteConnection::establish(&path.display().to_string()).unwrap();
    diesel::sql_query("SELECT name FROM sqlite_master WHERE type = 'table'")
        .load::<Name>(&mut conn)
        .unwrap()
        .into_iter()
        .map(|row| row.name)
        .collect()
}

/// With no fleet and no shard, boot applies every scope to the one
/// database. A plugin can then register `Control` or `Shards` and not
/// check the topology.
#[tokio::test]
async fn every_scope_reaches_the_only_database() {
    use crate::migrate::MigrationScope;
    const CONTROL: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_control_migrations");
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");
    const EVERYWHERE: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_ok");

    let tmp = tempfile::tempdir().unwrap();
    let only = tmp.path().join("app.db");
    let mut config = AutumnConfig {
        profile: Some("dev".into()),
        ..AutumnConfig::default()
    };
    config.database.url = Some(format!("sqlite://{}", only.display()));
    setup_database(
        &config,
        vec![
            ("app", EVERYWHERE, MigrationScope::Everywhere, None),
            ("plugin", CONTROL, MigrationScope::Control, None),
            ("plugin", SHARDS, MigrationScope::Shards, None),
        ],
        None,
        None,
        None,
        false,
        RepositoryCommitHookQueueMigrationMode::Runtime,
    )
    .await
    .expect("the database sets up");

    let tables = tables(&only);
    for table in ["gizmos", "scope_control_rows", "scope_shard_rows"] {
        assert!(tables.contains(&table.to_owned()), "{table}: {tables:?}");
    }
}

/// A `Shards` set reaches a fleet database made before the set existed
/// (on its next open) and a new one.
#[tokio::test]
async fn a_shard_set_reaches_new_and_opened_fleet_databases() {
    use crate::migrate::MigrationScope;
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");

    let tmp = tempfile::tempdir().unwrap();
    let (config, fleet, _state) = booted(tmp.path());
    let old = fleet.key_for("slot-1").unwrap();
    fleet.provision(&old).await.unwrap();
    fleet.close_all().await;
    assert!(!tables(&fleet.path_of(&old)).contains(&"scope_shard_rows".to_owned()));

    let all = Arc::new(vec![
        (
            "framework",
            crate::migrate::FRAMEWORK_MIGRATIONS,
            MigrationScope::Everywhere,
            None,
        ),
        ("app", SHARDS, MigrationScope::Shards, None),
    ]);
    let fleet = crate::db::fleet::build_for_app(&config, None, &all)
        .unwrap()
        .expect("a fleet is configured");
    let opened = fleet.open(&old).await.unwrap();
    assert!(table_exists(&opened, "scope_shard_rows").await);
    let new = fleet.open_for("slot-2").await.unwrap();
    assert!(table_exists(&new, "scope_shard_rows").await);
    assert!(!table_exists(&new, "api_tokens").await);
    fleet.close_all().await;
}

/// A custom pool provider must say which file its control pool opens
/// (`DatabaseTopology::with_migration_url`), or the fleet cannot rule out
/// that it lies inside the root: boot refuses rather than guess.
#[test]
fn a_fleet_requires_a_custom_provider_to_name_its_control_database() {
    let err = fleet_control_target_identified(true, None).unwrap_err();
    assert!(err.contains("with_migration_url"), "{err}");
    fleet_control_target_identified(true, Some("sqlite:///srv/control.db"))
        .expect("named: checked against the root");
    // Named, but not a file: framework state would vanish on restart.
    for target in [
        "sqlite::memory:",
        "file::memory:?cache=shared",
        "postgres://db/app",
    ] {
        let err = fleet_control_target_identified(true, Some(target)).unwrap_err();
        assert!(err.contains("file-backed"), "{target}: {err}");
    }
    fleet_control_target_identified(false, None)
        .expect("the built-in provider opens the configured url, already checked");
}

/// The boot path builds the fleet from the same folded list it migrates
/// the control database with, minus the control-plane set: tenant files
/// get the shard framework tables, never `api_tokens` or the job queue.
#[tokio::test]
async fn the_boot_fleet_gets_the_shard_sets_and_never_the_control_set() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = AutumnConfig {
        profile: Some("dev".into()),
        ..AutumnConfig::default()
    };
    config.database.url = Some(format!(
        "sqlite://{}",
        tmp.path().join("control.db").display()
    ));
    config.database.fleet = Some(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Slot,
        root: tmp.path().join("fleet").display().to_string(),
        path: None,
        max_open: 4,
        max_resident_bytes: 0,
        pool_size: 1,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    });
    let all = Arc::new(vec![
        (
            "framework",
            crate::migrate::FRAMEWORK_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        ),
        (
            "version-history",
            crate::version_history::VERSION_HISTORY_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        ),
    ]);
    let fleet = crate::db::fleet::build_for_app(&config, None, &all)
        .unwrap()
        .expect("a fleet is configured");
    let db = fleet.open_for("acme").await.unwrap();
    assert!(table_exists(&db, "_autumn_version_history").await);
    assert!(!table_exists(&db, "api_tokens").await);
    assert!(!table_exists(&db, "autumn_jobs").await);

    config.database.fleet = None;
    assert!(
        crate::db::fleet::build_for_app(&config, None, &Arc::new(Vec::new()))
            .unwrap()
            .is_none()
    );
}

/// A set for a Postgres schema never reaches a SQLite fleet.
#[test]
fn a_schema_set_refuses_the_fleet() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = AutumnConfig::default();
    config.database.url = Some(format!(
        "sqlite://{}",
        tmp.path().join("control.db").display()
    ));
    config.database.fleet = Some(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Slot,
        root: tmp.path().join("fleet").display().to_string(),
        path: None,
        max_open: 4,
        max_resident_bytes: 0,
        pool_size: 1,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    });
    let all = Arc::new(vec![(
        "app",
        crate::version_history::VERSION_HISTORY_MIGRATIONS,
        crate::migrate::MigrationScope::Everywhere,
        Some("marketing"),
    )]);
    let Err(err) = crate::db::fleet::build_for_app(&config, None, &all) else {
        panic!("a schema set must not reach a fleet");
    };
    assert!(err.contains("schema `marketing`"), "{err}");
}

/// A control database plus a slot fleet under `dir`, the way `run()` sees
/// them: the config, the built fleet, and an `AppState` carrying it.
#[allow(
    clippy::literal_string_with_formatting_args,
    reason = "fleet path templates use {placeholders}"
)]
fn booted(dir: &std::path::Path) -> (AutumnConfig, crate::db::fleet::DatabaseFleet, AppState) {
    let mut config = AutumnConfig {
        profile: Some("dev".into()),
        ..AutumnConfig::default()
    };
    config.database.url = Some(format!("sqlite://{}", dir.join("control.db").display()));
    config.database.fleet = Some(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Slot,
        root: dir.join("fleet").display().to_string(),
        path: None,
        max_open: 4,
        max_resident_bytes: 0,
        pool_size: 1,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    });
    let all = Arc::new(vec![(
        "framework",
        crate::migrate::FRAMEWORK_MIGRATIONS,
        crate::migrate::MigrationScope::Everywhere,
        None,
    )]);
    let fleet = crate::db::fleet::build_for_app(&config, None, &all)
        .unwrap()
        .expect("a fleet is configured");
    let control = crate::db::create_pool(&config.database)
        .unwrap()
        .expect("a control url is configured");
    let state = AppState::for_test().with_pool(control.clone()).with_shards(
        crate::sharding::ShardSet::from_fleet(fleet.clone(), control),
    );
    (config, fleet, state)
}

/// `run()`'s fleet runtime: every open database gets a commit-hook worker,
/// the pending-work sweeper runs until its token fires, and cancelling the
/// token closes every database before the task ends.
#[tokio::test]
async fn the_fleet_runtime_closes_every_database_on_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let (_config, fleet, state) = booted(tmp.path());
    let (shutdown, sweep) = (
        tokio_util::sync::CancellationToken::new(),
        tokio_util::sync::CancellationToken::new(),
    );
    let runtime = start_fleet_runtime(&state, shutdown.clone(), Some(sweep.clone()))
        .await
        .expect("the app has a fleet");
    let names: Vec<String> = state
        .health_indicator_registry()
        .run_all()
        .await
        .into_iter()
        .map(|result| result.name)
        .collect();
    assert!(
        names.iter().any(|name| name == "fleet:sweeper"),
        "{names:?}"
    );
    let db = fleet.open_for("acme").await.unwrap();
    // The worker runs against the database's own pool.
    assert!(!db.closed().is_cancelled());
    drop(db);
    assert_eq!(fleet.stats().open, 1);
    sweep.cancel();
    runtime
        .sweeper
        .expect("a server runs the sweeper loop")
        .await
        .unwrap();
    shutdown.cancel();
    runtime.maintenance.await.unwrap();
    assert_eq!(fleet.stats().open, 0, "shutdown closed every database");

    assert!(
        start_fleet_runtime(&AppState::for_test(), shutdown, None)
            .await
            .is_none(),
        "no fleet, no runtime"
    );
}

/// `[database.fleet.ownership]` (issue #3233): boot claims the ranges on
/// the control database before the first open, registers
/// `fleet:ownership`, opens under the epoch, and releases at shutdown.
#[tokio::test]
async fn the_fleet_runtime_claims_and_releases_slot_ownership() {
    use crate::db::fleet_ownership::{SlotOwnershipStore as _, SqlSlotOwnership};
    let tmp = tempfile::tempdir().unwrap();
    let (mut config, fleet, state) = booted(tmp.path());
    if let Some(fleet_config) = config.database.fleet.as_mut() {
        fleet_config.ownership = Some(crate::config::FleetOwnershipConfig {
            owner: "host-a".to_owned(),
            slots: vec![crate::config::SlotSpec::Range("0-16383".to_owned())],
            lease_secs: 30,
        });
    }
    state.insert_extension(config);
    let shutdown = tokio_util::sync::CancellationToken::new();
    let runtime = start_fleet_runtime(&state, shutdown.clone(), None)
        .await
        .expect("the app has a fleet");
    assert!(fleet.ownership().is_some());
    assert!(
        state
            .health_indicator_registry()
            .contains(crate::db::fleet_ownership::OWNERSHIP_INDICATOR)
    );
    let db = fleet.open_for("acme").await.unwrap();
    assert_eq!(db.epoch().map(crate::lock::FencingToken::get), Some(1));
    drop(db);

    shutdown.cancel();
    runtime.maintenance.await.unwrap();
    runtime.ownership.expect("ownership runs").finish().await;
    let store = SqlSlotOwnership::new(state.pool().cloned().unwrap(), state.clock_arc());
    let rows = store.rows().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].lease_expires_ms <= state.clock().now().as_millisecond(),
        "released at shutdown"
    );
}

/// `AppBuilder::fleet_ownership_store`: boot prepares and claims on the
/// installed store, and makes no ownership table on the control database.
#[tokio::test]
async fn the_fleet_runtime_claims_on_the_installed_ownership_store() {
    use crate::db::fleet_ownership::MemoryOwnership;
    use diesel_async::RunQueryDsl as _;
    #[derive(diesel::QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }
    let tmp = tempfile::tempdir().unwrap();
    let (mut config, fleet, state) = booted(tmp.path());
    if let Some(fleet_config) = config.database.fleet.as_mut() {
        fleet_config.ownership = Some(crate::config::FleetOwnershipConfig {
            owner: "host-a".to_owned(),
            slots: vec![crate::config::SlotSpec::Range("0-16383".to_owned())],
            lease_secs: 30,
        });
    }
    state.insert_extension(config);
    let builder = super::app().fleet_ownership_store(MemoryOwnership::new(state.clock_arc()));
    super::run_state_initializers(builder.state_initializers, &state);

    let shutdown = tokio_util::sync::CancellationToken::new();
    let runtime = start_fleet_runtime(&state, shutdown.clone(), None)
        .await
        .expect("the app has a fleet");
    let db = fleet.open_for("acme").await.unwrap();
    assert_eq!(db.epoch().map(crate::lock::FencingToken::get), Some(1));
    drop(db);
    let store = crate::fleet::ownership_store(&state).expect("installed");
    let rows = store.rows().await.unwrap();
    assert_eq!(rows.len(), 1, "the claim is on the installed store");
    assert_eq!(rows[0].owner.as_str(), "host-a");

    let mut conn = state.pool().unwrap().get().await.unwrap();
    let tables: Count = diesel::sql_query(
        "SELECT COUNT(*) AS n FROM sqlite_master WHERE name = '_autumn_fleet_slot_owners'",
    )
    .get_result(&mut *conn)
    .await
    .unwrap();
    assert_eq!(
        tables.n, 0,
        "no SQL ownership table on the control database"
    );
    drop(conn);

    shutdown.cancel();
    runtime.maintenance.await.unwrap();
    runtime.ownership.expect("ownership runs").finish().await;
    let rows = store.rows().await.unwrap();
    assert!(
        rows[0].lease_expires_ms <= state.clock().now().as_millisecond(),
        "released on the installed store"
    );
}

/// `resolve::<SqliteEngine>` finds the fleet of `[database.fleet]`.
#[tokio::test]
async fn resolve_finds_the_sqlite_fleet_of_the_app() {
    let tmp = tempfile::tempdir().unwrap();
    let (_config, fleet, state) = booted(tmp.path());
    let found = crate::fleet::fleet_of::<crate::db::fleet::SqliteEngine>(&state)
        .expect("the shard-set fleet");
    assert_eq!(found.root(), fleet.root());
    let lease = crate::fleet::resolve_key::<crate::db::fleet::SqliteEngine>(&state, "acme")
        .await
        .unwrap();
    assert_eq!(lease.key(), &fleet.key_for("acme").unwrap());
    let mut parts = http::Request::builder()
        .uri("/")
        .extension(crate::sharding::ShardKeyOverride("acme".to_owned()))
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let lease = crate::fleet::resolve::<crate::db::fleet::SqliteEngine>(&mut parts, &state)
        .await
        .unwrap();
    assert!(lease.status().max_size > 0, "derefs to the pool");
}

/// The fleet did not close within the shutdown budget: renewals stop, but
/// nothing is released while databases may still be open.
#[tokio::test]
async fn a_fleet_that_did_not_close_stops_renewing_without_a_release() {
    use crate::db::fleet_ownership::{SlotOwnershipStore as _, SqlSlotOwnership};
    let tmp = tempfile::tempdir().unwrap();
    let (mut config, _fleet, state) = booted(tmp.path());
    if let Some(fleet_config) = config.database.fleet.as_mut() {
        fleet_config.ownership = Some(crate::config::FleetOwnershipConfig {
            owner: "host-a".to_owned(),
            slots: vec![crate::config::SlotSpec::Range("0-16383".to_owned())],
            lease_secs: 30,
        });
    }
    state.insert_extension(config);
    let shutdown = tokio_util::sync::CancellationToken::new();
    let runtime = start_fleet_runtime(&state, shutdown.clone(), None)
        .await
        .expect("the app has a fleet");
    let renewals = runtime.ownership.expect("ownership runs").abandon();
    tokio::time::timeout(std::time::Duration::from_secs(5), renewals)
        .await
        .expect("the renew loop stops")
        .unwrap();
    let store = SqlSlotOwnership::new(state.pool().cloned().unwrap(), state.clock_arc());
    let rows = store.rows().await.unwrap();
    assert!(
        rows[0].lease_expires_ms > state.clock().now().as_millisecond(),
        "not released: the leases lapse"
    );
    shutdown.cancel();
    runtime.maintenance.await.unwrap();
}

/// `[replication]` on a fleet app: the fleet replicates next to the control
/// database, reports `replication:fleet`, and refuses a second install.
#[tokio::test]
async fn fleet_replication_installs_beside_the_control_database() {
    let tmp = tempfile::tempdir().unwrap();
    let (config, fleet, state) = booted(tmp.path());
    let replicas = tmp.path().join("replicas");
    std::fs::create_dir(&replicas).unwrap();
    let replication_config = crate::config::ReplicationConfig {
        enabled: true,
        path: Some(replicas.display().to_string()),
        ..crate::config::ReplicationConfig::default()
    };
    let control_url = config.database.url.clone().unwrap();
    let runtime = crate::time::spawn_blocking(move || {
        crate::replication::build(
            &replication_config,
            &control_url,
            "dev",
            None,
            Arc::new(crate::time::SystemClock),
        )
    })
    .await
    .unwrap()
    .expect("a file destination builds");
    crate::fleet::ReplicaSource::from_runtime(
        &runtime,
        std::time::Duration::from_secs(30),
        std::time::Duration::from_secs(5),
    )
    .install(&state);

    start_fleet_replication(&state, &config).unwrap();
    assert!(fleet.replicating());
    assert!(
        state
            .health_indicator_registry()
            .contains(crate::db::fleet_replication::FLEET_REPLICATION_INDICATOR)
    );
    let again = start_fleet_replication(&state, &config).unwrap_err();
    assert!(again.to_string().contains("already replicates"), "{again}");
    if let Some(replication) = fleet.replication() {
        replication.stop();
    }

    start_fleet_replication(&AppState::for_test(), &config)
        .expect("no fleet, nothing to replicate");
}

/// `[database.fleet.ownership]` with `[replication]` off: the boot logs one
/// warning, and installs nothing.
#[tokio::test]
async fn fleet_ownership_without_replication_warns_once_at_boot() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut config, fleet, state) = booted(tmp.path());
    if let Some(fleet_config) = config.database.fleet.as_mut() {
        fleet_config.ownership = Some(crate::config::FleetOwnershipConfig {
            owner: "host-a".to_owned(),
            slots: Vec::new(),
            lease_secs: 30,
        });
    }
    let warnings = crate::db::fleet::test_engine::Warnings::capture();

    start_fleet_replication(&state, &config).unwrap();
    start_fleet_replication(&state, &config).unwrap();

    assert!(!fleet.replicating());
    assert_eq!(
        warnings.matching(crate::db::fleet::UNREPLICATED_WARNING),
        1,
        "{warnings:?}"
    );
}

/// `AUTUMN_MIGRATE=1` on a fleet app migrates every database on disk and
/// reports the count; an app without a fleet migrates nothing.
#[tokio::test]
async fn migrate_mode_migrates_every_fleet_database() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut config, fleet, _state) = booted(tmp.path());
    for tenant in ["acme", "globex"] {
        fleet.open_for(tenant).await.unwrap();
    }
    fleet.close_all().await;
    let all = Arc::new(vec![(
        "framework",
        crate::migrate::FRAMEWORK_MIGRATIONS,
        crate::migrate::MigrationScope::Everywhere,
        None,
    )]);
    // Created databases are migrated already: nothing is pending.
    assert_eq!(migrate_fleet_or_exit(&config, Arc::clone(&all)).await, 0);
    config.database.fleet = None;
    assert_eq!(migrate_fleet_or_exit(&config, all).await, 0);
}

/// The `AUTUMN_MIGRATE=1` fleet pass applies a `Shards` set to each
/// database on disk and never a `Control` set, as boot does.
#[tokio::test]
async fn migrate_mode_applies_only_the_shard_sets_to_the_fleet() {
    use crate::migrate::MigrationScope;
    const CONTROL: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_control_migrations");
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");

    let tmp = tempfile::tempdir().unwrap();
    let (config, fleet, _state) = booted(tmp.path());
    let keys: Vec<_> = ["acme", "globex"]
        .iter()
        .map(|tenant| fleet.key_for(tenant).unwrap())
        .collect();
    for key in &keys {
        fleet.provision(key).await.unwrap();
    }
    fleet.close_all().await;

    let all = Arc::new(vec![
        (
            "framework",
            crate::migrate::FRAMEWORK_MIGRATIONS,
            MigrationScope::Everywhere,
            None,
        ),
        ("app", CONTROL, MigrationScope::Control, None),
        ("app", SHARDS, MigrationScope::Shards, None),
    ]);
    assert_eq!(migrate_fleet_or_exit(&config, all).await, keys.len());
    for key in &keys {
        let tables = tables(&fleet.path_of(key));
        assert!(tables.contains(&"scope_shard_rows".to_owned()), "{key}");
        assert!(!tables.contains(&"scope_control_rows".to_owned()), "{key}");
        assert!(!tables.contains(&"api_tokens".to_owned()), "{key}");
    }
}
