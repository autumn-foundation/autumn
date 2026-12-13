//! Database bootstrap, migrations, shard guards, the fleet and the connection budget.

#[cfg(feature = "db")]
use std::sync::Arc;

#[cfg(feature = "db")]
use crate::config::AutumnConfig;
use crate::route::Route;
#[cfg(feature = "db")]
use crate::state::AppState;

#[cfg(feature = "db")]
use super::PoolProviderFactory;
use super::ScopedGroup;
#[cfg(feature = "db")]
use super::ShardProviderFactory;
#[cfg(feature = "sqlite")]
use super::modes_env::exit_stop_managed_pg;
use super::validation::is_mutating_method;

#[cfg(feature = "db")]
pub(super) struct DatabaseBootstrap {
    pub(super) topology: Option<crate::db::DatabaseTopology>,
    pub(super) shards: Option<crate::sharding::ShardSet>,
    pub(super) replica_readiness: Option<crate::migrate::ReplicaMigrationReadiness>,
    pub(super) replica_migration_check: Option<(String, String)>,
}

/// Build the `ShardSet` for a sharded app (or `None` when no `[[database.shards]]`
/// are configured). Resolves the shard router first: an explicit
/// `with_shard_router` wins; otherwise [`DirectoryRouting::Enabled`] opts into the
/// control-DB directory router (bound to the just-built control primary pool);
/// otherwise the hash router. The directory flag is documented as having no
/// effect without shards, so a shardless profile that leaves it enabled must not
/// fail startup — hence the early `None` return.
///
/// `listener` gates the directory-router cache-invalidation
/// listener: it opens control-DB connections, so it is spawned only at real
/// runtime, never during a static build (`autumn build`) which must not touch
/// the database.
#[cfg(feature = "db")]
pub(super) async fn resolve_shard_set(
    config: &AutumnConfig,
    shard_router: Option<Arc<dyn crate::sharding::ShardRouter>>,
    shard_provider: Option<ShardProviderFactory>,
    directory_routing: DirectoryRouting,
    listener: DirectoryListener,
    topology: Option<&crate::db::DatabaseTopology>,
) -> Result<Option<crate::sharding::ShardSet>, String> {
    if !config.database.has_shards() {
        return Ok(None);
    }
    let router: Arc<dyn crate::sharding::ShardRouter> = match shard_router {
        Some(explicit) => explicit,
        None if directory_routing == DirectoryRouting::Enabled => {
            let control_primary = topology
                .map(crate::db::DatabaseTopology::primary)
                .ok_or_else(|| {
                    "directory_shard_router is enabled but no control database is configured. \
                     The directory router needs a control `database.primary_url`/`url` to read \
                     the tenant→shard directory. Set one, or disable directory routing to use \
                     the hash router."
                        .to_owned()
                })?;
            let control_max = control_primary.status().max_size;
            if control_max < 2 {
                return Err(format!(
                    "directory_shard_router requires a control database pool of at least 2 \
                     connections, but the configured maximum is {control_max}. Directory \
                     routing checks out a second control connection during extraction to \
                     resolve the tenant→shard key, which deadlocks a pool sized to 1 when a \
                     handler already holds a control connection (e.g. `Db` + `ShardedDb`). \
                     Increase the control pool size (database.pool.max_size), or disable \
                     directory routing to use the hash router."
                ));
            }
            // Postgres takes the statement timeout as i32 milliseconds.
            let timeout_ms = config.database.statement_timeout.map_or(0, |d| {
                u64::try_from(d.as_millis())
                    .unwrap_or(i32::MAX as u64)
                    .min(i32::MAX as u64)
            });
            let dir_router = Arc::new(
                crate::sharding::DirectoryShardRouter::new(control_primary.clone())
                    .with_statement_timeout_ms(timeout_ms),
            );
            // LISTEN/NOTIFY evicts cached tenant→shard mappings fleet-wide when a re-pin commits,
            // rather than after the TTL.
            if listener == DirectoryListener::Spawn {
                // Prefer the provider-resolved URL: managed Postgres has none in config.
                if let Some(control_url) = topology
                    .and_then(crate::db::DatabaseTopology::migration_url)
                    .or_else(|| config.database.effective_primary_url())
                {
                    // Detached: dropping the JoinHandle leaves the listener running.
                    #[cfg(feature = "postgres")]
                    drop(
                        crate::sharding::DirectoryShardRouter::spawn_invalidation_listener(
                            Arc::clone(&dir_router),
                            control_url.to_owned(),
                            crate::sharding::DEFAULT_DIRECTORY_INVALIDATION_SWEEP_INTERVAL,
                        ),
                    );
                    // LISTEN needs `postgres`. Without it, no listener starts.
                    #[cfg(not(feature = "postgres"))]
                    let _ = control_url;
                } else {
                    tracing::warn!(
                        "directory shard routing is enabled but no control database URL is \
                         configured (database.primary_url/url is unset, e.g. a custom \
                         DatabasePoolProvider supplied the control pool); the cache-\
                         invalidation LISTEN/NOTIFY task cannot be started, so directory \
                         re-pins will only take effect after the cache TTL expires rather \
                         than fleet-wide on commit"
                    );
                }
            }
            dir_router
        }
        None => Arc::new(crate::sharding::HashShardRouter),
    };
    let set = match shard_provider {
        Some(factory) => {
            let topologies = factory(config.database.clone())
                .await
                .map_err(|e| format!("Failed to create shard pools: {e}"))?;
            // A custom provider bypasses `create_shard_topology`'s statement-timeout check, so
            // enforce it here.
            #[cfg(feature = "sqlite")]
            {
                // Name a `cache=shared` shard in the lock-wait wording when there is one (#2881).
                // Topologies pair positionally with configured shards; prefer the resolved target.
                let target = topologies
                    .iter()
                    .zip(&config.database.shards)
                    .map(|(topology, shard)| {
                        topology
                            .migration_url()
                            .unwrap_or(shard.primary_url.as_str())
                    })
                    .find(|url| crate::db::sqlite_target_is_shared_cache(url))
                    .unwrap_or_default();
                crate::db::reject_sqlite_unsupported_timeouts(&config.database, target)
                    .map_err(|e| format!("Failed to create shard pools: {e}"))?;
            }
            crate::sharding::build_shard_set(&config.database, topologies, router)
        }
        None => crate::sharding::create_shard_set(&config.database, router)
            .map(|set| set.expect("has_shards() checked above")),
    }
    .map_err(|e| format!("Failed to configure shards: {e}"))?;
    Ok(Some(set))
}

#[cfg(feature = "db")]
#[allow(clippy::too_many_lines)]
pub(super) async fn setup_database(
    config: &AutumnConfig,
    migrations: Vec<crate::migrate::RegisteredMigrations>,
    pool_provider: Option<PoolProviderFactory>,
    shard_provider: Option<ShardProviderFactory>,
    shard_router: Option<Arc<dyn crate::sharding::ShardRouter>>,
    directory_shard_router: bool,
    hook_queue_migration_mode: RepositoryCommitHookQueueMigrationMode,
) -> Result<DatabaseBootstrap, String> {
    // Before any pool exists, so every SQLite connection opens with `wal_autocheckpoint = 0` and
    // only the replicator checkpoints (#1628).
    if config.replication.as_ref().is_some_and(|r| r.enabled) {
        crate::db::set_sqlite_replication_active();
    }
    // `EmbeddedMigrations` cannot be cloned, and a SQLite fleet (ADR 0019) migrates each tenant
    // database from this list long after boot.
    let migrations = Arc::new(migrations_with_repository_framework_migrations(
        migrations,
        FrameworkTables::registered(),
        hook_queue_migration_mode,
    ));
    // An explicit `with_shard_router` wins in `resolve_shard_set`, so it never uses the directory
    // table; do not migrate it either.
    let directory_routing =
        DirectoryRouting::resolve(shard_router.as_ref(), directory_shard_router, config);
    #[cfg(feature = "sqlite")]
    if config.database.fleet.is_some() && shard_router.is_some() {
        tracing::warn!(
            "with_shard_router is ignored: database.fleet routes each key to its own \
             database by fleet mode (ADR 0019)"
        );
    }
    // The directory table is control-plane only, so it stays out of the shared list above, which
    // every shard also applies.
    let control_tables = ControlTables {
        directory: directory_migration_is_required(
            directory_routing,
            config.database.has_shards(),
            hook_queue_migration_mode,
        ),
        shard_map: shard_map_migration_is_required(
            config.database.has_shards(),
            hook_queue_migration_mode,
        ),
    };
    let check_replica_migrations = !migrations.is_empty();
    #[cfg(feature = "sqlite")]
    let custom_pool_provider = pool_provider.is_some();
    let topology = match pool_provider {
        Some(factory) => factory(config.database.clone()).await,
        None => crate::db::create_topology(&config.database),
    }
    .map_err(|e| format!("Failed to create database pool: {e}"))?;
    // A custom pool provider can bypass the built-in statement-timeout check, so repeat it once a
    // pool exists. A provider returning `Ok(None)` runs without a database and must still boot.
    #[cfg(feature = "sqlite")]
    if let Some(topology) = topology.as_ref() {
        // Prefer the provider-resolved target so the message names the pool actually built.
        let target = topology
            .migration_url()
            .or_else(|| config.database.effective_primary_url())
            .unwrap_or_default();
        crate::db::reject_sqlite_unsupported_timeouts(&config.database, target)
            .map_err(|e| format!("Failed to create database pool: {e}"))?;
    }

    // A static build (`autumn build`) must not touch the database.
    let runtime_boot = hook_queue_migration_mode == RepositoryCommitHookQueueMigrationMode::Runtime;
    let shards = match resolve_shard_set(
        config,
        shard_router,
        shard_provider,
        directory_routing,
        if runtime_boot {
            DirectoryListener::Spawn
        } else {
            DirectoryListener::Skip
        },
        topology.as_ref(),
    )
    .await
    {
        Ok(shards) => shards,
        Err(e) => {
            // The control topology is already up, and the caller's `process::exit` skips
            // `Drop`, so stop any managed Postgres child now.
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            return Err(e);
        }
    };

    // A provider may resolve its URL at runtime (managed Postgres); migrations target the pool
    // actually built. A provider returning `Ok(None)` opts out of migrations too.
    let provider_migration_url = topology
        .as_ref()
        .and_then(|t| t.migration_url())
        .map(str::to_owned);

    // Sharding is Postgres-only (#1614): a sqlite control target with sharding, or any `sqlite:`
    // shard, fails fast. Empty when the shard loop will not run.
    #[cfg(feature = "sqlite")]
    let sqlite_guard_shard_urls: Vec<&str> = if shards.is_some() {
        config
            .database
            .shards
            .iter()
            .map(|shard| shard.primary_url.as_str())
            .collect()
    } else {
        Vec::new()
    };
    #[cfg(feature = "sqlite")]
    #[allow(clippy::question_mark)] // managed-pg child must be stopped before returning
    if let Err(e) = sqlite_sharding_unsupported_guard(
        if topology.is_some() {
            provider_migration_url
                .as_deref()
                .or_else(|| config.database.effective_primary_url())
        } else {
            None
        },
        control_tables.directory || control_tables.shard_map || config.database.has_shards(),
        &sqlite_guard_shard_urls,
    ) {
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;
        return Err(e);
    }

    run_startup_migrations(
        config,
        topology.as_ref(),
        shards.as_ref(),
        provider_migration_url,
        Arc::clone(&migrations),
        control_tables,
    )
    .await;

    // A SQLite fleet (ADR 0019) becomes the shard set: one file per tenant or slot, each migrated
    // when it opens. Runtime only, so a static build creates no fleet directory.
    #[cfg(feature = "sqlite")]
    let shards = match (runtime_boot, topology.as_ref()) {
        (true, Some(topology)) => {
            if config.database.fleet.is_some() {
                fleet_control_target_identified(custom_pool_provider, topology.migration_url())?;
            }
            crate::db::fleet::build_for_app(config, topology.migration_url(), &migrations)?.map_or(
                shards,
                |fleet| {
                    tracing::info!(
                        mode = %fleet.mode(),
                        root = %fleet.root().display(),
                        max_open = fleet.max_open(),
                        "SQLite database fleet ready"
                    );
                    Some(crate::sharding::ShardSet::from_fleet(
                        fleet,
                        topology.primary().clone(),
                    ))
                },
            )
        }
        _ => shards,
    };

    // Reconcile each `#[derivation]` against its state table (#1769). A registry collision stops
    // the boot; a database failure only logs, since a stale derivation shows in
    // `/actuator/derivations`. `if let`, not `?`, so the managed-pg child is stopped first.
    #[allow(clippy::question_mark)]
    if runtime_boot
        && crate::derivation::has_derivation_descriptors()
        && let Err(e) = start_derivation_backfill(
            topology.as_ref(),
            shards.as_ref(),
            crate::db::TxTimeouts::from_config(&config.database),
        )
        .await
    {
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;
        return Err(e);
    }

    let (replica_readiness, replica_migration_check) = if topology
        .as_ref()
        .is_some_and(|topology| check_replica_migrations && topology.replica().is_some())
    {
        match (
            config.database.effective_primary_url(),
            config.database.replica_url.as_deref(),
        ) {
            (Some(primary_url), Some(replica_url)) => {
                let primary_url = primary_url.to_owned();
                let replica_url = replica_url.to_owned();
                let readiness = crate::migrate::check_replica_migration_readiness_blocking(
                    primary_url.clone(),
                    replica_url.clone(),
                )
                .await;
                (Some(readiness), Some((primary_url, replica_url)))
            }
            _ => (None, None),
        }
    } else {
        (None, None)
    };

    if check_replica_migrations && let Some(set) = &shards {
        check_shard_replica_migration_parity(config, set).await;
    }

    // Refuse to boot when the auto-split slot map differs from the one persisted on first boot,
    // which would silently misroute data.
    #[allow(clippy::question_mark)]
    if let Err(e) = Box::pin(enforce_shard_map_guard(
        config,
        topology.as_ref(),
        runtime_boot,
    ))
    .await
    {
        // `if let`, not `?`, so the managed-pg child is stopped first.
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;
        return Err(e);
    }

    Ok(DatabaseBootstrap {
        topology,
        shards,
        replica_readiness,
        replica_migration_check,
    })
}

/// Batches one boot backfill round runs before it returns its connection.
///
/// The connection goes back to the pool between rounds. A `SQLite` pool is often
/// size 1, so a sweep that held its only connection would stall every request
/// for the length of the sweep.
#[cfg(feature = "db")]
pub(super) const BOOT_BACKFILL_BATCHES: usize = 8;

/// Reconcile the declared derivations on every primary, then repair them in the
/// background.
///
/// Reconciliation runs inline because it is two statements per derivation and
/// the answer decides what the backfill has to do. The backfill itself is
/// spawned: it sweeps whole parent tables, so blocking the boot on it would
/// delay serving traffic the maintained columns are already correct for.
///
/// A sharded app reconciles and repairs on **every shard primary** as well as on
/// the control primary. The state-table migration is applied to shards too, and
/// shards are where the tenant rows live, so a shard that never reconciled would
/// hold a stale derived column forever.
///
/// A registry collision is returned to the caller and stops the boot. Two
/// derivations on one parent column double count every mutation, which is data
/// corruption, so booting on it is worse than not booting.
///
/// A database failure is logged and skipped instead. The backfill is **not**
/// spawned for a target whose reconcile failed: the sweep reads the state the
/// reconcile writes, so sweeping after a failed reconcile would work from a
/// stale answer.
///
/// `timeouts` are the app's configured transaction timeouts. This runs at
/// boot, outside any request, so the reconcile and the backfill batches get
/// them from here (#3057).
#[cfg(feature = "db")]
pub(super) async fn start_derivation_backfill(
    topology: Option<&crate::db::DatabaseTopology>,
    shards: Option<&crate::sharding::ShardSet>,
    timeouts: crate::db::TxTimeouts,
) -> Result<(), String> {
    // No connection needed, so a collision is caught before any data is touched.
    crate::derivation::check_registered_derivations()
        .map_err(|error| format!("Invalid `#[derivation]` registry: {error}"))?;

    let mut targets: Vec<(String, crate::db::Pool<crate::db::RuntimeConnection>)> = Vec::new();
    if let Some(topology) = topology {
        targets.push(("control".to_owned(), topology.primary().clone()));
    }
    if let Some(shards) = shards {
        for shard in shards.iter() {
            targets.push((
                format!("shard {}", shard.name()),
                shard.primary_pool().clone(),
            ));
        }
    }

    for (label, pool) in targets {
        let mut conn = match pool.get().await {
            Ok(conn) => conn,
            Err(error) => {
                tracing::warn!(
                    %error,
                    database = %label,
                    "no connection to reconcile derivation definitions"
                );
                continue;
            }
        };
        match timeouts
            .scope(crate::derivation::ensure_derivations(&mut conn))
            .await
        {
            Ok(enqueued) => {
                if !enqueued.is_empty() {
                    tracing::info!(
                        database = %label,
                        derivations = ?enqueued,
                        "derivation definitions changed; backfill enqueued"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    database = %label,
                    "could not reconcile derivation definitions; \
                     see /actuator/derivations"
                );
                continue;
            }
        }
        drop(conn);
        spawn_derivation_backfill(label, pool, timeouts);
    }
    Ok(())
}

/// Sweep one target's enqueued derivations in the background, a few batches per
/// pooled connection.
///
/// The loop is what keeps the connection borrowed briefly. Each round checks out
/// a connection, runs [`BOOT_BACKFILL_BATCHES`] batches, returns the connection
/// and repeats while the report still lists work. Several replicas doing this
/// cooperate: each batch locks the derivation's state row, so they take turns on
/// one sweep instead of racing.
#[cfg(feature = "db")]
pub(super) fn spawn_derivation_backfill(
    label: String,
    pool: crate::db::Pool<crate::db::RuntimeConnection>,
    timeouts: crate::db::TxTimeouts,
) {
    tokio::spawn(async move {
        let options = crate::derivation::BackfillOptions {
            max_batches: Some(BOOT_BACKFILL_BATCHES),
            ..crate::derivation::BackfillOptions::default()
        };
        let mut completed: Vec<String> = Vec::new();
        let mut rows_repaired = 0usize;
        let mut rounds = 0usize;
        loop {
            let mut conn = match pool.get().await {
                Ok(conn) => conn,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        database = %label,
                        "no connection to backfill derivations"
                    );
                    return;
                }
            };
            let report = match timeouts
                .scope(crate::derivation::run_backfill(&mut conn, &options))
                .await
            {
                Ok(report) => report,
                Err(error) => {
                    tracing::warn!(%error, database = %label, "derivation backfill failed");
                    return;
                }
            };
            drop(conn);
            completed.extend(report.completed);
            rows_repaired += report.rows_repaired;
            if report.in_progress.is_empty() {
                break;
            }
            rounds += 1;
            // A round that ran no batch is stuck: another round would do the same. Any batch
            // advances a checkpoint that only moves forward, so the loop terminates.
            if report.batches_run == 0 {
                tracing::warn!(
                    database = %label,
                    pending = ?report.in_progress,
                    rounds,
                    "derivation backfill made no progress; see /actuator/derivations"
                );
                break;
            }
        }
        if !completed.is_empty() || rows_repaired > 0 {
            tracing::info!(
                database = %label,
                completed = ?completed,
                rows_repaired,
                "derivation backfill finished"
            );
        }
    });
}

/// Apply the embedded migration sets control-first, then to each shard in
/// declaration order, failing fast on the first apply error: a
/// half-migrated fleet that boots is worse than a crashed deploy, and
/// already-migrated targets are idempotently skipped on retry.
///
/// `run_pending_locked` polls with `std::thread::sleep` (up to 60 s under
/// contention), so the whole sequence runs off the Tokio worker threads in
/// one blocking task that owns the embedded migration sets.
/// Apply pending migrations for one target in the `AUTUMN_MIGRATE=1` one-shot,
/// returning the number applied — or exiting non-zero on failure.
///
/// Uses the same locked applier the startup path uses
/// ([`run_pending_locked`](crate::migrate::run_pending_locked)). Failure messages
/// are REDACTED to a value-free reason plus the target label (`control` /
/// `shard:<name>`): the underlying [`MigrationError`](crate::migrate::MigrationError)
/// can wrap a driver string that embeds the connection URL, and the deploy path
/// must never print a DB URL or secret.
#[cfg(feature = "postgres")]
pub(super) fn apply_pending_or_exit(
    database_url: &str,
    migrations: impl diesel::migration::MigrationSource<diesel::pg::Pg> + Send,
    target: &str,
    lock_policy: crate::migrate::MigrationLockPolicy,
) -> usize {
    match crate::migrate::run_pending_locked_with_policy(
        database_url,
        migrations,
        None,
        lock_policy,
    ) {
        Ok(result) => result.applied.len(),
        Err(error) => {
            let reason = match error {
                crate::migrate::MigrationError::Connection(_) => {
                    "could not connect to the database"
                }
                crate::migrate::MigrationError::Migration(_) => "a migration failed to apply",
                crate::migrate::MigrationError::LockContention { .. } => {
                    "a migration timed out on a table lock on every attempt"
                }
                _ => "migration error",
            };
            eprintln!("autumn migrate: {reason} (target {target})");
            // `process::exit` skips `Drop`; stop any managed Postgres child so it is not orphaned.
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop();
            std::process::exit(1);
        }
    }
}

/// A build without `postgres` cannot migrate a Postgres target. It prints an
/// error and exits.
#[cfg(all(feature = "db", not(feature = "postgres")))]
pub(super) fn apply_pending_or_exit(
    _database_url: &str,
    _migrations: impl diesel::migration::MigrationSource<crate::db::RuntimeBackend> + Send,
    target: &str,
    _lock_policy: crate::migrate::MigrationLockPolicy,
) -> usize {
    eprintln!(
        "autumn migrate: {} (target {target})",
        crate::migrate::NO_POSTGRES_MSG
    );
    std::process::exit(1);
}

/// Apply pending migrations for one `SQLite` target in the `AUTUMN_MIGRATE=1`
/// one-shot, returning the number applied — or exiting non-zero on failure
/// (issue #1614, PR3).
///
/// The `SQLite` counterpart to [`apply_pending_or_exit`]: it uses the unlocked
/// [`run_pending_sqlite`](crate::migrate::run_pending_sqlite) harness (`SQLite`
/// is single-writer, so there is no advisory lock and no cross-process race to
/// serialize) and REDACTS failure messages to a value-free reason plus the
/// target label, exactly like the Postgres path, so a driver string embedding
/// the database path is never printed.
#[cfg(feature = "sqlite")]
pub(super) fn apply_pending_sqlite_or_exit(
    database_url: &str,
    migrations: impl diesel::migration::MigrationSource<diesel::sqlite::Sqlite> + Send,
    target: &str,
) -> usize {
    // A migrated in-memory schema never reaches the runtime pool, so reject it before
    // `run_pending_sqlite`, whose error would be redacted below and lose the guidance (#1614).
    if let Some(err) = crate::migrate::reject_in_memory_migrations(database_url, &migrations) {
        eprintln!("autumn migrate: {err} (target {target})");
        std::process::exit(1);
    }
    match crate::migrate::run_pending_sqlite(database_url, migrations) {
        Ok(result) => result.applied.len(),
        Err(error) => {
            let reason = match error {
                crate::migrate::MigrationError::Connection(_) => {
                    "could not connect to the database"
                }
                crate::migrate::MigrationError::Migration(_) => "a migration failed to apply",
                _ => "migration error",
            };
            eprintln!("autumn migrate: {reason} (target {target})");
            std::process::exit(1);
        }
    }
}

/// The per-process fleet work [`start_fleet_runtime`] started.
#[cfg(feature = "sqlite")]
pub(super) struct FleetRuntime {
    /// The idle sweeper. It closes every database when its token fires.
    pub(super) maintenance: tokio::task::JoinHandle<()>,
    /// The pending-work sweeper loop, when one runs.
    pub(super) sweeper: Option<tokio::task::JoinHandle<()>>,
    /// Slot ownership (issue #3233), when configured.
    pub(super) ownership: Option<FleetOwnershipRuntime>,
}

/// The ownership loop of a fleet. It renews while the databases close, then
/// [`finish`](Self::finish) releases the ranges.
#[cfg(feature = "sqlite")]
pub(super) struct FleetOwnershipRuntime {
    fleet: crate::db::fleet::DatabaseFleet,
    stop: tokio_util::sync::CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

#[cfg(feature = "sqlite")]
impl FleetOwnershipRuntime {
    /// Stop renewing, then release the ranges so the next owner can claim at
    /// once. Call it after the fleet closed its databases. Another process
    /// on the volume, or unshipped frames, keep the ranges: they lapse.
    pub(super) async fn finish(self) {
        self.stop.cancel();
        let _ = self.handle.await;
        if self.fleet.release_ownership().await {
            tracing::info!("shutdown: fleet slot ranges released");
        }
    }

    /// Stop renewing without a release: the fleet did not close within the
    /// shutdown budget, so databases may still be open. The ranges lapse.
    /// The loop ends within a renew interval; the caller need not wait.
    pub(super) fn abandon(self) -> tokio::task::JoinHandle<()> {
        self.stop.cancel();
        self.handle
    }
}

/// Claim this host's slot ranges and install them on the fleet (issue #3233):
/// the ownership table on the control database, one first claim, the renew
/// loop and the `fleet:ownership` indicator. `None` without
/// `[database.fleet.ownership]`.
#[cfg(feature = "sqlite")]
pub(super) async fn start_fleet_ownership(
    state: &AppState,
    fleet: &crate::db::fleet::DatabaseFleet,
) -> Result<Option<FleetOwnershipRuntime>, String> {
    let Some(config) = state.config().database.fleet.and_then(|f| f.ownership) else {
        return Ok(None);
    };
    // The fleets of engine plugins join the same ownership (issue #3826).
    crate::fleet::join_ownership(state, fleet, &config)
        .await
        .map_err(|e| e.to_string())?;
    let stop = tokio_util::sync::CancellationToken::new();
    let handle = fleet.spawn_ownership(stop.clone());
    Ok(Some(FleetOwnershipRuntime {
        fleet: fleet.clone(),
        stop,
        handle,
    }))
}

/// Start the per-process work of a `[database.fleet]` (ADR 0019): a commit-hook
/// worker for each database while it is open, the idle sweeper, which closes
/// every database when `shutdown` fires, and the pending-work sweeper
/// (issue 3234). `None` when the app has no fleet.
///
/// The hook worker runs in every role, `web` included. A fleet database's
/// queue can only be drained by a process that has the database open, and a
/// `worker` process does not discover fleet databases, so gating this on the
/// role would leave a `web` process's after-commit hooks pending forever.
/// Rows are claimed one at a time under `BEGIN IMMEDIATE` with a lease, so two
/// processes draining one database is safe.
///
/// The pending-work sweeper is installed in every role, so enqueue code marks
/// its database. A failed install stops the process. Its loop runs only with
/// `sweep` (a server, not a one-off task). A process with the `fleet_relay`
/// capability opens closed databases and relays their outbox. Without it, the
/// process drains the hooks of the databases it has open.
#[cfg(feature = "sqlite")]
pub(super) async fn start_fleet_runtime(
    state: &AppState,
    shutdown: tokio_util::sync::CancellationToken,
    sweep: Option<tokio_util::sync::CancellationToken>,
) -> Option<FleetRuntime> {
    let fleet = state.shards()?.fleet()?.clone();
    // Fatal: a host that cannot tell which slots it owns must not serve.
    let ownership = match start_fleet_ownership(state, &fleet).await {
        Ok(ownership) => ownership,
        Err(error) => {
            tracing::error!(%error, "SQLite fleet slot ownership could not start");
            eprintln!("SQLite fleet slot ownership could not start: {error}");
            exit_stop_managed_pg();
            std::process::exit(1);
        }
    };
    fleet.add_lifecycle(Arc::new(FleetCommitHookWorkers {
        #[cfg(feature = "ws")]
        channels: state.channels().clone(),
    }));
    let options = crate::db::fleet_sweeper::FleetSweeperOptions {
        relay: state.capabilities().fleet_relay,
        ..crate::db::fleet_sweeper::FleetSweeperOptions::default()
    };
    // Fatal: without the sweeper, enqueue code marks nothing, and work in a
    // database that closes waits for its next open, silently.
    let sweeper = match crate::db::fleet_sweeper::FleetSweeper::install_with(state, options).await {
        Ok(sweeper) => sweeper,
        Err(error) => {
            tracing::error!(%error, "the SQLite fleet sweeper could not start");
            eprintln!("the SQLite fleet sweeper could not start: {error}");
            exit_stop_managed_pg();
            std::process::exit(1);
        }
    };
    let sweeper = sweeper
        .zip(sweep)
        .map(|(sweeper, token)| sweeper.spawn(token));
    Some(FleetRuntime {
        maintenance: fleet.spawn_maintenance(shutdown),
        sweeper,
        ownership,
    })
}

/// Replicate every database of the app's `SQLite` fleet next to the control
/// database (ADR 0019 §5), with the installer an engine plugin calls. A
/// no-op without a fleet.
#[cfg(feature = "sqlite")]
pub(super) fn start_fleet_replication(
    state: &AppState,
    config: &AutumnConfig,
) -> Result<(), crate::fleet::InstallReplicationError> {
    let (Some(fleet), Some(fleet_config)) = (
        state.shards().and_then(crate::sharding::ShardSet::fleet),
        config.database.fleet.as_ref(),
    ) else {
        return Ok(());
    };
    crate::fleet::install_replication(state, fleet, fleet_config).map(|_| ())
}

/// Runs the durable commit-hook worker of each open fleet database, and stops
/// it when the database closes. Hooks enqueued on a database that is closed
/// are drained the next time it opens.
#[cfg(feature = "sqlite")]
pub(super) struct FleetCommitHookWorkers {
    #[cfg(feature = "ws")]
    channels: crate::channels::Channels,
}

#[cfg(feature = "sqlite")]
impl crate::db::fleet::FleetLifecycle for FleetCommitHookWorkers {
    fn on_open(&self, db: &crate::db::fleet::FleetDatabase) -> Result<(), String> {
        // A stop token apart from `db.closed()`: the fleet stops the worker
        // and waits for it before it closes the pool.
        let stop = tokio_util::sync::CancellationToken::new();
        #[cfg(feature = "ws")]
        let handle = crate::repository_commit_hooks::start_repository_commit_hook_worker(
            db.pool().clone(),
            Some(self.channels.clone()),
            stop.clone(),
        );
        #[cfg(not(feature = "ws"))]
        let handle = crate::repository_commit_hooks::start_repository_commit_hook_worker(
            db.pool().clone(),
            stop.clone(),
        );
        if let Some(handle) = handle {
            db.register_worker(stop, handle);
        }
        Ok(())
    }

    fn on_close(&self, db: &crate::db::fleet::FleetDatabase) {
        crate::repository_commit_hooks::forget_sqlite_repository_commit_hook_kick(db.pool());
    }
}

/// A fleet must know which file the control pool opens, to refuse one inside
/// its root. The built-in provider opens the configured URL, which
/// [`crate::db::fleet::build_for_app`] checks. A custom provider may open
/// anything, so it must name its target with
/// [`crate::db::DatabaseTopology::with_migration_url`]; without that, boot
/// refuses rather than guess.
#[cfg(feature = "sqlite")]
pub(super) fn fleet_control_target_identified(
    custom_pool_provider: bool,
    migration_url: Option<&str>,
) -> Result<(), String> {
    if !custom_pool_provider {
        return Ok(());
    }
    match migration_url {
        None => Err(
            "database.fleet with a custom DatabasePoolProvider: the provider's topology must \
             name its control database with DatabaseTopology::with_migration_url(...), so the \
             fleet can refuse a control file inside database.fleet.root"
                .to_owned(),
        ),
        Some(url)
            if crate::config::DatabaseBackend::detect(url)
                != Some(crate::config::DatabaseBackend::Sqlite)
                || crate::config::sqlite_url_file(url).is_none() =>
        {
            Err(format!(
                "database.fleet with a custom DatabasePoolProvider: the provider names its control \
                 database as {}, which is not a file-backed sqlite: database; a fleet keeps \
                 framework state (sessions, jobs, flags) there, so it must survive a restart",
                crate::db_url::redact_target(url)
            ))
        }
        Some(_) => Ok(()),
    }
}

/// Migrate every database of a `[database.fleet]` (ADR 0019) for the
/// `AUTUMN_MIGRATE=1` one-shot, returning the number of migrations applied, or
/// exiting non-zero when any database fails (each failure is printed, redacted).
#[cfg(feature = "sqlite")]
pub(super) async fn migrate_fleet_or_exit(
    config: &AutumnConfig,
    migrations: Arc<Vec<crate::migrate::RegisteredMigrations>>,
) -> usize {
    let fleet = match crate::db::fleet::build_for_app(config, None, &migrations) {
        Ok(Some(fleet)) => fleet,
        Ok(None) => return 0,
        Err(error) => {
            eprintln!("autumn migrate: {error}");
            std::process::exit(1);
        }
    };
    match fleet
        .migrate_all(crate::db::fleet::DEFAULT_FLEET_CONCURRENCY)
        .await
    {
        Ok(report) if report.failed.is_empty() => {
            eprintln!(
                "autumn migrate: fleet: {} database(s), {} migration(s) applied",
                report.databases, report.applied
            );
            report.applied
        }
        Ok(report) => {
            for (key, error) in &report.failed {
                eprintln!("autumn migrate: fleet database {key}: {error}");
            }
            eprintln!(
                "autumn migrate: fleet: {} of {} database(s) failed; the others are migrated",
                report.failed.len(),
                report.databases
            );
            std::process::exit(1);
        }
        Err(error) => {
            eprintln!("autumn migrate: fleet: {error}");
            std::process::exit(1);
        }
    }
}

/// Guard the startup-migration path against a **sharded** `SQLite` deployment.
///
/// PR3 (#1614) wired a working `SQLite` startup-migration path: registered
/// migrations now apply to a `sqlite://` control target through diesel's
/// `MigrationHarness` on a `SqliteConnection`, with no advisory lock (see
/// [`crate::migrate::run_pending_sqlite`] / [`crate::migrate::auto_migrate_sqlite`],
/// routed from [`run_startup_migrations`]). So registered migrations are no
/// longer rejected here — a `sqlite://` control target with `.migrations(...)`
/// boots and applies its schema.
///
/// What remains unsupported is **sharding on `SQLite`**: the shard-directory and
/// shard-map control tables and the per-shard fan-out are Postgres/sharding
/// primitives (advisory locks, Postgres DDL), and a single-node `SQLite`
/// deployment has no shards. Two situations are therefore rejected here with an
/// actionable message rather than attempting to create Postgres-shaped sharding
/// tables on `SQLite`:
///
///   * a `SQLite` **control** target for which the sharding control migrations
///     are required or shards are configured (`control_sharding_required` —
///     `control_tables.directory || control_tables.shard_map ||
///     config.database.has_shards()`); and
///   * any `SQLite` **shard** `primary_url`: the shard loop in
///     [`run_startup_migrations`] migrates every shard through the Postgres-only
///     harness, so a `sqlite:` shard is sharding-on-`SQLite` regardless of the
///     control backend. `shard_urls` is empty when the app is unsharded or the
///     shard loop won't run, so the Postgres path is unaffected.
///
/// Uses the same [`crate::config::DatabaseBackend::detect`] predicate as
/// `db::build_pool`, so the gate and the pool routing agree on what "is a
/// `SQLite` URL" means.
#[cfg(feature = "sqlite")]
pub(super) fn sqlite_sharding_unsupported_guard(
    control_url: Option<&str>,
    control_sharding_required: bool,
    shard_urls: &[&str],
) -> Result<(), String> {
    fn is_sqlite(url: &str) -> bool {
        crate::config::DatabaseBackend::detect(url) == Some(crate::config::DatabaseBackend::Sqlite)
    }
    if control_url.is_some_and(is_sqlite) && control_sharding_required {
        return Err(
            "SQLite deployments do not support sharding. The configured sqlite:// control target \
             has sharding enabled (shards and/or the directory/shard-map control migrations), \
             which is a Postgres-only capability \u{2014} remove the shard configuration to run \
             on SQLite, or use a Postgres control database. Tracking: #1614."
                .to_owned(),
        );
    }
    if shard_urls.iter().copied().any(is_sqlite) {
        return Err(
            "SQLite deployments do not support sharding. A configured shard targets a SQLite \
             database, and per-shard migration/fan-out is a Postgres-only capability \u{2014} \
             remove the SQLite shard configuration to run on SQLite, or use Postgres shard \
             targets. Tracking: #1614."
                .to_owned(),
        );
    }
    Ok(())
}

/// Combine the app's registered migration sets with the two standalone
/// shard-directory / shard-map control migrations — applied straight from
/// their own `const`s rather than through `migrations` — into one input for
/// [`crate::migrate::compute_migration_disambiguation`]. Without this, a
/// plugin claiming one of those fixed, framework-owned versions under a
/// different name would skip past collision detection entirely, since
/// neither standalone set is otherwise part of the registered `migrations`
/// this function is given.
///
/// The two standalone sets are included only when `shards_configured` is
/// true. An unsharded app (including every `sqlite` app, which rejects
/// sharding outright) never applies either set, so including them
/// unconditionally would treat their fixed versions as live collision
/// participants for an app that will never actually record them — risking
/// an already-applied, unrelated migration being reassigned a new
/// substitute the moment this framework version is adopted, purely because
/// of a coincidental version match against a migration that was never a
/// real collision for that app. `shards_configured` (`database.has_shards()`)
/// is a conservative superset of the precise runtime conditions
/// `ControlTables::directory`/`ControlTables::shard_map` gate the
/// actual apply on (both imply shards are configured; the converse doesn't
/// hold for e.g. an explicit custom shard router) — deliberately so: BOTH
/// call sites (`run_startup_migrations` and the `autumn migrate` CLI path,
/// which cannot cheaply reconstruct the precise runtime flags) must use the
/// IDENTICAL condition, or the two paths could reach different
/// disambiguation decisions for the same migration depending on which one
/// happens to run first — the exact hazard this whole mechanism exists to
/// avoid. The residual narrow case (a sharded app using an explicit custom
/// router) may see a harmless, unnecessary disambiguation entry for a shard
/// version it will never apply; that is safe, just imprecise.
///
/// `keep` selects one side by [`MigrationScope`](crate::migrate::MigrationScope):
/// the control map and the shard map each read only the sets of their side.
/// With no scoped set, both maps equal the map over every set.
/// Build one pool per `[database.roles.<boundary>]`. With no roles,
/// no extension: `pool_for` then gives the primary pool. A role that cannot
/// get a pool stops the boot.
#[cfg(feature = "db")]
pub(super) fn install_role_pools(state: &AppState, config: &AutumnConfig) {
    if config.database.roles.is_empty() {
        return;
    }
    match crate::db::create_role_pools(&config.database) {
        Ok(pools) => state.insert_extension(pools),
        Err(error) => {
            tracing::error!(error = %error, "Failed to build the database role pools");
            std::process::exit(1);
        }
    }
}

#[cfg(feature = "db")]
pub(super) fn migration_sets_for_disambiguation(
    migrations: &[crate::migrate::RegisteredMigrations],
    shards_configured: bool,
    keep: impl Fn(crate::migrate::MigrationScope) -> bool,
) -> Vec<(&str, &crate::migrate::EmbeddedMigrations)> {
    let owned = migrations
        .iter()
        .filter(move |(_, _, scope, _)| keep(*scope))
        .map(|(name, set, _, _)| (*name, set));
    if shards_configured {
        owned
            .chain([
                (
                    "shard-directory",
                    &crate::sharding::SHARD_DIRECTORY_MIGRATIONS,
                ),
                ("shard-map", &crate::sharding::SHARD_MAP_MIGRATIONS),
            ])
            .collect()
    } else {
        owned.collect()
    }
}

#[cfg(feature = "db")]
#[allow(clippy::too_many_lines)]
pub(super) async fn run_startup_migrations(
    config: &AutumnConfig,
    control: Option<&crate::db::DatabaseTopology>,
    shards: Option<&crate::sharding::ShardSet>,
    provider_migration_url: Option<String>,
    migrations: Arc<Vec<crate::migrate::RegisteredMigrations>>,
    control_tables: ControlTables,
) {
    let control_url = if control.is_some() {
        // The runtime pool is built from the provider-resolved URL, so migrate that one even when
        // a stale `database.url` is still configured.
        provider_migration_url
            .or_else(|| config.database.effective_primary_url().map(str::to_owned))
    } else {
        None
    };
    let shard_targets: Vec<(String, String)> = if shards.is_some() {
        config
            .database
            .shards
            .iter()
            .map(|shard| (format!("shard:{}", shard.name), shard.primary_url.clone()))
            .collect()
    } else {
        Vec::new()
    };
    let profile = config.profile.clone();
    let auto_migrate = config.database.auto_migrate;
    let auto_in_prod = config.database.auto_migrate_in_production;
    let lock_policy = crate::migrate::MigrationLockPolicy::from_config(&config.database);
    // Computed on the final registered set, so a version collision between any two sources is
    // renamed rather than one migration silently skipped. One map per side: control-only and
    // shard-only sets never share a database.
    let only_database = control_is_only_database(config);
    let disambiguation_sets = migration_sets_for_disambiguation(
        &migrations,
        config.database.has_shards(),
        control_takes(only_database),
    );
    let disambiguated = crate::migrate::compute_migration_disambiguation(&disambiguation_sets);
    let shard_disambiguated =
        crate::migrate::compute_migration_disambiguation(&migration_sets_for_disambiguation(
            &migrations,
            config.database.has_shards(),
            crate::migrate::MigrationScope::reaches_shards,
        ));
    #[cfg(feature = "sqlite")]
    let sqlite_history_sets = crate::migrate::sqlite_collision_pairs(&disambiguation_sets);
    if let Some(conflict) = crate::migrate::schema_registration_conflict(&migrations) {
        tracing::error!("{conflict}");
        std::process::exit(1);
    }
    let migration_result = crate::time::spawn_blocking(move || {
        // SQLite is single-writer, so there is no advisory lock (#1614). Sharding was already
        // rejected by `sqlite_sharding_unsupported_guard`, so no shard work follows.
        #[cfg(feature = "sqlite")]
        if let Some(url) = control_url.as_deref()
            && crate::config::DatabaseBackend::detect(url)
                == Some(crate::config::DatabaseBackend::Sqlite)
        {
            // SQLite has no schemas. Refuse before anything writes.
            if let Some(schema) =
                control_sets(&migrations, only_database).find_map(|(_, schema)| schema)
            {
                tracing::error!(
                    schema,
                    target = "control",
                    "A migration set targets a Postgres schema, but the database is SQLite. \
                     SQLite has no schemas. Register the set with `migrations` instead."
                );
                std::process::exit(1);
            }
            // A migration already applied under a version the map now renames has its record
            // moved, so it does not run twice. A report-only boot touches nothing.
            if crate::migrate::should_auto_apply(profile.as_deref(), auto_migrate, auto_in_prod)
                && let Err(error) = crate::migrate::adopt_sqlite_collision_history(
                    url,
                    &sqlite_history_sets,
                    &disambiguated,
                )
            {
                tracing::error!(
                    error = %error,
                    target = "control",
                    "Could not move an already-applied migration's version record"
                );
                std::process::exit(1);
            }
            for (mig, _) in control_sets(&migrations, only_database) {
                crate::migrate::auto_migrate_sqlite(
                    url,
                    profile.as_deref(),
                    auto_migrate,
                    auto_in_prod,
                    crate::migrate::DisambiguatedMigrations::new(mig, &disambiguated),
                    "control",
                );
            }
            return;
        }

        if let Some(url) = control_url {
            for (mig, schema) in control_sets(&migrations, only_database) {
                crate::migrate::auto_migrate(
                    &url,
                    profile.as_deref(),
                    auto_migrate,
                    auto_in_prod,
                    crate::migrate::SchemaMigrations::new(
                        crate::migrate::DisambiguatedMigrations::new(mig, &disambiguated),
                        schema,
                    ),
                    "control",
                    lock_policy,
                );
            }
            // Control-plane only: never applied to the shard targets below.
            if control_tables.directory {
                crate::migrate::auto_migrate(
                    &url,
                    profile.as_deref(),
                    auto_migrate,
                    auto_in_prod,
                    crate::migrate::DisambiguatedMigrations::new(
                        &crate::sharding::SHARD_DIRECTORY_MIGRATIONS,
                        &disambiguated,
                    ),
                    "control",
                    lock_policy,
                );
            }
            // Also control-plane only, under the same auto-migrate decision as the app's sets
            // (#1903): a report-only boot reports the missing table instead of failing.
            if control_tables.shard_map {
                crate::migrate::auto_migrate(
                    &url,
                    profile.as_deref(),
                    auto_migrate,
                    auto_in_prod,
                    crate::migrate::DisambiguatedMigrations::new(
                        &crate::sharding::SHARD_MAP_MIGRATIONS,
                        &disambiguated,
                    ),
                    "control",
                    lock_policy,
                );
            }
        }
        // `shard_sets` leaves out control-plane sets such as `FRAMEWORK_MIGRATIONS`: shards hold
        // tenant data, matching what `autumn migrate --shard` applies.
        for (target, url) in &shard_targets {
            for (mig, schema) in shard_sets(&migrations) {
                crate::migrate::auto_migrate(
                    url,
                    profile.as_deref(),
                    auto_migrate,
                    auto_in_prod,
                    crate::migrate::SchemaMigrations::new(
                        crate::migrate::DisambiguatedMigrations::new(mig, &shard_disambiguated),
                        schema,
                    ),
                    target,
                    lock_policy,
                );
            }
        }
    })
    .await;
    if let Err(e) = migration_result {
        tracing::error!(error = %e, "Migration task panicked");
        // `process::exit` skips `Drop`, so stop any managed Postgres first. Async: the sync
        // `emergency_stop` would panic nesting a runtime.
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;
        std::process::exit(1);
    }
}

/// Per-shard replica migration parity feeds each shard's runtime state
/// (the analogue of `ProbeState`'s control-replica dependency), which
/// gates that shard's replica reads per its `replica_fallback`.
#[cfg(feature = "db")]
pub(super) async fn check_shard_replica_migration_parity(
    config: &AutumnConfig,
    set: &crate::sharding::ShardSet,
) {
    for (shard_config, shard) in config.database.shards.iter().zip(set.iter()) {
        let Some(replica_url) = shard_config.replica_url.as_deref() else {
            continue;
        };
        // The shard's health indicator re-runs this check on later probes; claim its throttle
        // slot for the check below.
        shard
            .runtime()
            .configure_migration_check(shard_config.primary_url.clone(), replica_url.to_owned());
        let _ = shard.runtime().parity_check_due();
        let readiness = crate::migrate::check_replica_migration_readiness_blocking(
            shard_config.primary_url.clone(),
            replica_url.to_owned(),
        )
        .await;
        if readiness.is_ready() {
            shard.runtime().mark_replica_migrations_ready();
        } else if let Some(detail) = readiness.detail() {
            tracing::warn!(
                shard = %shard.name(),
                detail = %detail,
                "shard replica migrations are not ready"
            );
            shard.runtime().mark_replica_migrations_unready(detail);
        }
    }
}

#[cfg(feature = "db")]
pub(super) const REPOSITORY_COMMIT_HOOK_QUEUE_MIGRATION: &str =
    "20260515000000_create_repository_commit_hook_queue";

#[cfg(feature = "db")]
pub(super) const VERSION_HISTORY_MIGRATION: &str = "20260526000000_create_version_history";

#[cfg(feature = "db")]
pub(super) const DERIVATION_MIGRATION: &str = "20260907101530_create_derivations";

/// Whether startup should create the control-plane `_autumn_shard_directory`
/// table. It is required only when directory routing is enabled AND shards are
/// configured AND we are in a real runtime boot — never during a static build
/// (`autumn build`, `AUTUMN_BUILD_STATIC=1`), which renders assets and must not
/// touch the database, mirroring how the other runtime framework migrations are
/// suppressed in [`migrations_with_repository_framework_migrations`].
#[cfg(feature = "db")]
pub(super) const fn directory_migration_is_required(
    directory_routing: DirectoryRouting,
    has_shards: bool,
    mode: RepositoryCommitHookQueueMigrationMode,
) -> bool {
    matches!(directory_routing, DirectoryRouting::Enabled)
        && has_shards
        && matches!(mode, RepositoryCommitHookQueueMigrationMode::Runtime)
}

/// Whether startup should create the control-plane `_autumn_shard_map` table.
/// Required whenever shards are configured and we are in a real runtime boot —
/// never during a static build (`autumn build`, `AUTUMN_BUILD_STATIC=1`).
/// The guard itself is further gated to auto-split mode inside
/// `enforce_shard_map_guard`; the table is always created when shards are
/// present so an app can switch from explicit to auto-split later without a
/// manual migration.
#[cfg(feature = "db")]
pub(super) const fn shard_map_migration_is_required(
    has_shards: bool,
    mode: RepositoryCommitHookQueueMigrationMode,
) -> bool {
    has_shards && matches!(mode, RepositoryCommitHookQueueMigrationMode::Runtime)
}

/// Row type for reading `_autumn_shard_map`.
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct ShardMapRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    shard_name: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    slots: String,
}

/// Check and persist the shard slot map in `_autumn_shard_map`.
///
/// This is the DB-backed core of the boot-time guard: it reads existing rows,
/// delegates to the pure [`crate::config::check_stored_slot_map`] for the
/// comparison, and persists the map on first boot (no rows yet). Factored out
/// of `enforce_shard_map_guard` so integration tests can drive it directly
/// without a full `AutumnConfig`.
///
/// # Errors
///
/// Returns a `String` error when the computed auto-split map differs from the
/// stored map, indicating a topology change that would silently misroute data.
#[cfg(feature = "postgres")]
pub async fn run_shard_map_guard(
    control_pool: &deadpool::managed::Pool<
        diesel_async::pooled_connection::AsyncDieselConnectionManager<
            diesel_async::AsyncPgConnection,
        >,
    >,
    computed: &[crate::config::ShardSlotAssignment],
    auto_split: bool,
) -> Result<(), String> {
    use diesel_async::RunQueryDsl as _;

    if !auto_split {
        return Ok(());
    }

    let mut conn = match control_pool.get().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(format!(
                "shard-map guard could not acquire a control connection: {e} — \
                 ensure the control database is reachable to enforce topology \
                 change detection"
            ));
        }
    };

    let rows: Vec<ShardMapRow> = match diesel::sql_query(
        "SELECT shard_name, slots FROM _autumn_shard_map ORDER BY shard_name",
    )
    .load::<ShardMapRow>(&mut conn)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return Err(format!(
                "shard-map guard could not read _autumn_shard_map: {e} — \
                 run `autumn migrate` to create the control schema before \
                 starting with auto-split shards"
            ));
        }
    };

    let stored: Vec<crate::config::ShardSlotAssignment> = rows
        .into_iter()
        .map(|r| crate::config::ShardSlotAssignment {
            name: r.shard_name,
            ranges: r.slots,
        })
        .collect();
    let stored_opt = if stored.is_empty() {
        None
    } else {
        Some(stored.as_slice())
    };

    crate::config::check_stored_slot_map(auto_split, computed, stored_opt)?;

    // First boot: persist the map in one transaction, since partial rows would fail the next
    // boot with a spurious mismatch.
    if stored.is_empty() {
        use diesel_async::AsyncConnection as _;
        let assignments: Vec<_> = computed.to_vec();
        conn.transaction::<(), diesel::result::Error, _>(async move |conn| {
            for assignment in &assignments {
                diesel::sql_query(
                    "INSERT INTO _autumn_shard_map (shard_name, slots) VALUES ($1, $2) \
                     ON CONFLICT (shard_name) DO UPDATE \
                     SET slots = EXCLUDED.slots, updated_at = NOW()",
                )
                .bind::<diesel::sql_types::Text, _>(&assignment.name)
                .bind::<diesel::sql_types::Text, _>(&assignment.ranges)
                .execute(conn)
                .await?;
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("shard-map guard could not persist map: {e}"))?;
    }

    Ok(())
}

/// Boot-time shard-map guard: compare the auto-split slot map against the
/// persisted map and refuse to start if they differ.
///
/// No-op when:
/// - not a runtime boot (static build),
/// - no shards configured,
/// - no control database topology, or
/// - the slot map uses explicit `slots` declarations (auto-split is inactive).
// Under `sqlite` the guard is a no-op: it runs Postgres SQL, and SQLite deployments are unsharded.
#[cfg(all(feature = "db", feature = "sqlite"))]
#[allow(clippy::unused_async)]
pub(super) async fn enforce_shard_map_guard(
    config: &AutumnConfig,
    topology: Option<&crate::db::DatabaseTopology>,
    runtime_boot: bool,
) -> Result<(), String> {
    let _ = (config, topology, runtime_boot);
    Ok(())
}

#[cfg(all(feature = "db", not(feature = "sqlite")))]
pub(super) async fn enforce_shard_map_guard(
    config: &AutumnConfig,
    topology: Option<&crate::db::DatabaseTopology>,
    runtime_boot: bool,
) -> Result<(), String> {
    if !runtime_boot || !config.database.has_shards() {
        return Ok(());
    }
    let Some(topology) = topology else {
        return Ok(());
    };
    if !config.database.shards_auto_split() {
        return Ok(());
    }
    let computed = config
        .database
        .resolved_shard_assignments()
        .map_err(|e| format!("shard-map guard: {e}"))?;
    run_shard_map_guard(topology.primary(), &computed, true).await
}

#[cfg(feature = "db")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RepositoryCommitHookQueueMigrationMode {
    Runtime,
    StaticBuild,
}

/// The framework tables the app's repositories need, which startup adds to the
/// migration list. See [`migrations_with_repository_framework_migrations`].
#[cfg(feature = "db")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FrameworkTables {
    /// A repository has commit hooks: the durable hook queue.
    pub(super) hook_queue: bool,
    /// A repository is versioned: the version history table.
    pub(super) version_history: bool,
    /// A derivation is registered: the derivations table.
    pub(super) derivations: bool,
}

#[cfg(feature = "db")]
impl FrameworkTables {
    /// The tables the descriptors linked into this binary need.
    pub(super) fn registered() -> Self {
        Self {
            hook_queue: crate::repository_commit_hooks::has_repository_commit_hook_descriptors(),
            version_history: crate::version_history::has_versioned_repository_descriptors(),
            derivations: crate::derivation::has_derivation_descriptors(),
        }
    }
}

/// The control-plane tables startup creates.
#[cfg(feature = "db")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ControlTables {
    /// `_autumn_shard_directory`. See [`directory_migration_is_required`].
    pub(super) directory: bool,
    /// `_autumn_shard_map`. See [`shard_map_migration_is_required`].
    pub(super) shard_map: bool,
}

/// Whether the shard set routes tenants through the control-DB directory.
#[cfg(feature = "db")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DirectoryRouting {
    /// The directory router, bound to the control primary pool.
    Enabled,
    /// An explicit router, or the hash router.
    Disabled,
}

#[cfg(feature = "db")]
impl DirectoryRouting {
    /// Directory routing applies when the builder or the config asks for it
    /// and no explicit `with_shard_router` is set, which always wins.
    pub(super) const fn resolve(
        explicit_router: Option<&Arc<dyn crate::sharding::ShardRouter>>,
        builder_requested: bool,
        config: &AutumnConfig,
    ) -> Self {
        if explicit_router.is_none()
            && (builder_requested || config.database.directory_shard_router)
        {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// Whether [`resolve_shard_set`] starts the directory router's cache-invalidation
/// listener. Only a runtime boot does: the listener opens control-DB connections.
#[cfg(feature = "db")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DirectoryListener {
    Spawn,
    Skip,
}

#[cfg(feature = "db")]
pub(super) fn migrations_with_repository_framework_migrations(
    mut migrations: Vec<crate::migrate::RegisteredMigrations>,
    tables: FrameworkTables,
    mode: RepositoryCommitHookQueueMigrationMode,
) -> Vec<crate::migrate::RegisteredMigrations> {
    if tables.hook_queue
        && mode == RepositoryCommitHookQueueMigrationMode::Runtime
        && !shard_applied_sets_include(&migrations, REPOSITORY_COMMIT_HOOK_QUEUE_MIGRATION)
    {
        migrations.push((
            "repository-commit-hooks",
            crate::repository_commit_hooks::REPOSITORY_COMMIT_HOOK_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        ));
    }
    if tables.version_history
        && mode == RepositoryCommitHookQueueMigrationMode::Runtime
        && !shard_applied_sets_include(&migrations, VERSION_HISTORY_MIGRATION)
    {
        migrations.push((
            "version-history",
            crate::version_history::VERSION_HISTORY_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        ));
    }
    if tables.derivations
        && mode == RepositoryCommitHookQueueMigrationMode::Runtime
        && !shard_applied_sets_include(&migrations, DERIVATION_MIGRATION)
    {
        migrations.push((
            "derivations",
            crate::derivation::DERIVATION_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        ));
    }
    migrations
}

/// Whether `migration_name` is already present in a set that shard targets will
/// actually apply — i.e. a *non*-control-framework set.
///
/// The full control [`FRAMEWORK_MIGRATIONS`](crate::migrate::FRAMEWORK_MIGRATIONS)
/// set is deliberately excluded: `run_startup_migrations` strips it from shard
/// targets, so a migration present *only* inside it never reaches the shards. If
/// de-duplication counted it, a sharded app that registers `FRAMEWORK_MIGRATIONS`
/// (and uses commit hooks / versioning) would skip appending the standalone
/// shard-required set yet have the control set filtered out on shards — leaving
/// shards without `_autumn_repository_commit_hook_queue` / `_autumn_version_history`.
/// Matching only shard-applied sets ensures the standalone set is appended
/// whenever the shards would otherwise be missing it. Re-applying it to the
/// control target is harmless: it shares the migration version already recorded
/// by the control framework set, so Diesel skips it there.
///
/// A scoped set ([`MigrationScope`](crate::migrate::MigrationScope)) does not
/// count: it misses the control database or the shards.
#[cfg(feature = "db")]
pub(super) fn shard_applied_sets_include(
    migrations: &[crate::migrate::RegisteredMigrations],
    migration_name: &str,
) -> bool {
    use crate::db::RuntimeBackend;
    use diesel::migration::{Migration, MigrationSource as _};

    migrations
        .iter()
        .filter(|(_, set, scope, _)| {
            crate::migrate::applied_scope(set, *scope) == crate::migrate::MigrationScope::Everywhere
        })
        .any(|(_, source, _, _)| {
            let Ok(source_migrations): Result<Vec<Box<dyn Migration<RuntimeBackend>>>, _> =
                source.migrations()
            else {
                return false;
            };

            source_migrations
                .iter()
                .any(|migration| migration.name().to_string() == migration_name)
        })
}

/// Whether the control database is the only database: no
/// `[[database.shards]]` and no `[database.fleet]`. It then gets every
/// scope, so a `Shards` set does not go missing on a one-database app.
#[cfg(feature = "db")]
pub(super) const fn control_is_only_database(config: &AutumnConfig) -> bool {
    !config.database.has_shards() && config.database.fleet.is_none()
}

/// The scope test of the control database. `only_database` is
/// [`control_is_only_database`].
#[cfg(feature = "db")]
pub(super) const fn control_takes(
    only_database: bool,
) -> impl Fn(crate::migrate::MigrationScope) -> bool {
    move |scope| only_database || scope.reaches_control()
}

/// The registered sets that go to the control database, each with its
/// schema. `only_database` is [`control_is_only_database`].
#[cfg(feature = "db")]
pub(super) fn control_sets(
    migrations: &[crate::migrate::RegisteredMigrations],
    only_database: bool,
) -> impl Iterator<Item = (&crate::migrate::EmbeddedMigrations, Option<&'static str>)> {
    let takes = control_takes(only_database);
    migrations
        .iter()
        .filter(move |(_, _, scope, _)| takes(*scope))
        .map(|(_, set, _, schema)| (set, *schema))
}

/// The registered sets that go to each shard, by
/// [`applied_scope`](crate::migrate::applied_scope): the control-plane
/// framework set never does. Each comes with its schema.
#[cfg(feature = "db")]
pub(super) fn shard_sets(
    migrations: &[crate::migrate::RegisteredMigrations],
) -> impl Iterator<Item = (&crate::migrate::EmbeddedMigrations, Option<&'static str>)> {
    migrations
        .iter()
        .filter(|(_, set, scope, _)| crate::migrate::applied_scope(set, *scope).reaches_shards())
        .map(|(_, set, _, schema)| (set, *schema))
}

#[cfg(feature = "db")]
pub(super) fn apply_replica_migration_readiness(
    state: &AppState,
    readiness: Option<crate::migrate::ReplicaMigrationReadiness>,
) {
    let Some(readiness) = readiness else {
        return;
    };

    if readiness.is_ready() {
        state.probes().mark_replica_migrations_ready();
    } else if let Some(detail) = readiness.detail() {
        state.probes().mark_replica_migrations_unready(detail);
    }
}

#[cfg(feature = "db")]
pub(super) fn configure_replica_migration_check(state: &AppState, check: Option<(String, String)>) {
    let Some((primary_url, replica_url)) = check else {
        return;
    };

    state
        .probes()
        .configure_replica_migration_check(primary_url, replica_url);
}

/// Refuse to start when a `#[repository(api = ...)]`-mounted route
/// has no paired `policy = ...` argument in `prod` profile builds.
///
/// The issue text spells out the rationale: silently shipping
/// auto-generated CRUD endpoints with no record-level authz is a
/// security regression. The escape hatch is
/// `[security] allow_unauthorized_repository_api = true`.
/// Pure offender-collection logic for
/// [`validate_repository_api_policies`].
///
/// Walks both top-level routes and routes registered under
/// `.scoped(prefix, layer, routes)` groups, returning every
/// `#[repository(api = ...)]`-mounted *mutating* route that has no
/// paired `policy = ...` argument. Read-only mounts (GET
/// `*_api_list` / `*_api_get`) are intentionally excluded — they
/// don't fit the "any authenticated user can write to any record"
/// footgun the issue calls out. Read-leak concerns are handled
/// separately by `scope = ...`.
///
/// Returned in (resource type name, api path) form, deduped per
/// `(type, path)` pair so a repository with multiple unguarded
/// methods only shows up once.
pub(super) fn collect_unguarded_repository_writes(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
) -> Vec<(String, String)> {
    let mut offenders: Vec<(String, String)> = Vec::new();
    let mut seen: std::collections::HashSet<(&'static str, &'static str)> =
        std::collections::HashSet::new();
    let mut record_route = |route: &Route| {
        if let Some(meta) = route.repository
            && !meta.has_policy
            && is_mutating_method(&route.method)
            && seen.insert((meta.resource_type_name, meta.api_path))
        {
            offenders.push((meta.resource_type_name.to_owned(), meta.api_path.to_owned()));
        }
    };
    for route in routes {
        record_route(route);
    }
    for group in scoped_groups {
        for route in &group.routes {
            record_route(route);
        }
    }
    offenders
}

/// Format a list of `(type, path)` offenders into the bulleted
/// listing the startup tracing emits. Pure so the format string
/// can be unit-tested without going through `tracing` machinery.
pub(super) fn format_unguarded_repository_listing(offenders: &[(String, String)]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let mut first = true;
    for (name, path) in offenders {
        if !first {
            s.push('\n');
        }
        first = false;
        write!(s, "  - #[repository({name}, api = \"{path}\")]").unwrap();
    }
    s
}

/// The connections that the control topology and the shard pools may open,
/// and the backend that selects the boot advice.
#[cfg(feature = "db")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionBudget {
    /// All pools together, at their maximum size.
    pub total: usize,
    /// The backend, with the database count on `SQLite`.
    pub backend: crate::config::ConnectionBackend,
}

/// The connection budget of the control topology and the shard set.
#[cfg(feature = "db")]
pub fn connection_budget(
    topology: Option<&crate::db::DatabaseTopology>,
    shards: Option<&crate::sharding::ShardSet>,
) -> ConnectionBudget {
    let control = topology.map_or(0, |topology| {
        topology.primary().status().max_size
            + topology.replica().map_or(0, |pool| pool.status().max_size)
    });
    let total = control + shards.map_or(0, crate::sharding::ShardSet::total_max_connections);
    let backend = if cfg!(feature = "sqlite") {
        let control_databases =
            topology.map_or(0, |topology| 1 + usize::from(topology.replica().is_some()));
        let shard_databases = shards.map_or(0, crate::sharding::ShardSet::total_databases);
        crate::config::ConnectionBackend::Sqlite {
            databases: control_databases + shard_databases,
        }
    } else {
        crate::config::ConnectionBackend::Postgres
    };
    ConnectionBudget { total, backend }
}

/// The boot warnings for `budget`: a high connection count and, on `SQLite`,
/// open files near `open_file_limit`. A `threshold` of `0` silences both.
#[cfg(feature = "db")]
pub fn connection_budget_warnings(
    budget: &ConnectionBudget,
    threshold: usize,
    open_file_limit: Option<u64>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    warnings.extend(crate::config::total_connections_warning(
        budget.total,
        threshold,
        budget.backend,
    ));
    // On SQLite the open files can pass the process limit at any connection
    // count.
    if let crate::config::ConnectionBackend::Sqlite { databases } = budget.backend {
        let files = crate::config::sqlite_open_files(budget.total, databases);
        warnings.extend(crate::config::open_files_warning(
            files,
            open_file_limit,
            threshold,
        ));
    }
    warnings
}
