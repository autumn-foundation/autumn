//! The boot-time replication of a fleet, for every engine.
//!
//! Core builds the `[replication]` destination at boot, before the startup
//! hooks run. [`install_replication`] connects one fleet to it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::AppState;
use crate::config::DatabaseFleetConfig;
use crate::db::fleet::DatabaseFleet;
use crate::db::fleet_engine::FleetEngine;
use crate::db::fleet_replication::{FLEET_REPLICATION_INDICATOR, FleetReplication};
use crate::fleet_layout::{FleetLayoutError, FleetName, ReplicaKeyTemplate};
use crate::replication::{ReplicaDestination, ReplicationSettings};

/// The boot warning for a replica key template with no base placeholder.
pub const NO_BASE_WARNING: &str = "replica_key has no base placeholder: the replica keys \
     do not change with the profile, so two profiles on one destination write the same keys";

/// What [`install_replication`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplicationInstall {
    /// The fleet ships to the `[replication]` destination.
    Installed,
    /// `[replication]` is off. Nothing ships.
    NoReplication,
}

/// Why [`install_replication`] did not install.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InstallReplicationError {
    /// The fleet replicates already.
    #[error("the fleet already replicates")]
    AlreadyReplicates,
    /// Another fleet of the same name ships to this replica root. Two
    /// fleets with one name and one tenant id write the same keys. Give one
    /// of them a name with [`DatabaseFleet::named`].
    #[error(
        "another fleet ({claimed_by}) named {name:?} already ships to the replica root {root:?}; \
         one replica root holds one fleet of each name: give each other fleet its own name \
         (DatabaseFleet::named)"
    )]
    RootInUse {
        /// The replica key root of the fleet.
        root: String,
        /// The fleet name, or `default`.
        name: String,
        /// The fleet root of the fleet that ships there.
        claimed_by: String,
    },
    /// A fleet of another name ships here from the same fleet root. Two
    /// fleets on one directory open each other's files.
    #[error(
        "the fleet {claimed_by:?} already ships from the fleet root {root:?}; give each fleet \
         its own root"
    )]
    FleetRootShared {
        /// The fleet root on the volume.
        root: String,
        /// The name of the fleet that ships from it, or `default`.
        claimed_by: String,
    },
    /// `replica_key` breaks a rule, or puts a root at or above the
    /// replication root.
    #[error("invalid fleet replica key: {0}")]
    ReplicaKey(crate::fleet_layout::FleetLayoutError),
    /// The replica keys of another fleet can meet the keys of this fleet.
    #[error(
        "the fleet {claimed_by:?} lists replica keys under {other:?}, and the fleet {name:?} \
         lists them under {prefix:?}; one prefix starts with the other, so the two fleets can \
         write the same keys: give each fleet its own replica_key"
    )]
    ReplicaKeyInUse {
        /// The listing prefix of this fleet.
        prefix: String,
        /// The fleet name, or `default`.
        name: String,
        /// The listing prefix of the other fleet.
        other: String,
        /// The name of the other fleet, or `default`.
        claimed_by: String,
    },
    /// The OS did not start the replication thread. Stop the boot.
    #[error("could not start the fleet replication thread")]
    Thread(#[source] std::io::Error),
}

/// Holds what `[replication]` built at boot. Core puts it in the app state.
pub struct ReplicaSource {
    destination: Arc<dyn ReplicaDestination>,
    settings: ReplicationSettings,
    lag_alert_after: Duration,
    final_flush: Duration,
    /// The fleets that ship here, by name. `None` is the default fleet. One
    /// fleet of each name per source.
    claimed: Mutex<BTreeMap<Option<FleetName>, Claim>>,
}

/// One fleet that ships to a [`ReplicaSource`].
struct Claim {
    /// The fleet root on the volume.
    root: PathBuf,
    /// The prefix that lists the replica of each database of the fleet.
    listing: String,
}

impl ReplicaSource {
    /// The source of the `[replication]` runtime core built.
    pub(crate) fn from_runtime(
        runtime: &crate::replication::ReplicationRuntime,
        lag_alert_after: Duration,
        final_flush: Duration,
    ) -> Self {
        Self {
            destination: Arc::clone(runtime.replicator.destination()),
            settings: runtime.settings.clone(),
            lag_alert_after,
            final_flush,
            claimed: Mutex::new(BTreeMap::new()),
        }
    }

    /// Puts the source in `state`.
    pub(crate) fn install(self, state: &AppState) {
        state.insert_extension(self);
    }
}

/// Connects `fleet` to the `[replication]` destination of the app.
///
/// An engine plugin calls it from its `on_startup` hook, after
/// `DatabaseFleet::with_engine` and before the first open:
///
/// ```rust,ignore
/// let fleet = DatabaseFleet::with_engine(&config, DuckDbEngine::new())?;
/// autumn_web::fleet::install_replication(&state, &fleet, &config)?;
/// state.insert_extension(fleet);
/// ```
///
/// It builds the [`FleetReplication`] from `[replication]` and from
/// `config` (`restore_missing`, `replica_retention_after_delete`,
/// `restore_check_sample`, `replication_workers`, `replica_key`). It keeps the tombstones
/// on the control database, installs the replication on the fleet,
/// registers the `replication:fleet` indicator and starts the loop. The
/// `SQLite` fleet of `[database.fleet]` uses the same function.
///
/// Call it at boot, before the first open. `config` is the section the fleet
/// was built from.
///
/// With `[replication]` off it installs nothing. When `config` turns on
/// ownership, it then logs one warning: a standby that becomes the owner
/// opens empty databases. When `restore_missing` is on, it also logs a
/// warning. A one-off task (`autumn task`) builds no
/// `[replication]`, so there it returns [`ReplicationInstall::NoReplication`].
///
/// Shutdown stays with the plugin. Start `fleet.spawn_maintenance(token)`
/// at boot. At shutdown, cancel the token and await the handle: it closes
/// every database, ships the last generations and stops the loop. A bare
/// `close_all` does not stop the loop.
///
/// # Errors
///
/// [`InstallReplicationError::AlreadyReplicates`] for a second call on one
/// fleet, [`InstallReplicationError::RootInUse`] when another fleet ships
/// to the replica root, [`InstallReplicationError::ReplicaKey`] for a
/// `replica_key` that breaks a rule,
/// [`InstallReplicationError::ReplicaKeyInUse`] when the replica keys of
/// another fleet can meet the keys of this fleet, and
/// [`InstallReplicationError::Thread`] when the
/// loop thread does not start. After `Thread` the fleet keeps a replica
/// with no loop: stop the boot.
pub fn install_replication<E: FleetEngine>(
    state: &AppState,
    fleet: &DatabaseFleet<E>,
    config: &DatabaseFleetConfig,
) -> Result<ReplicationInstall, InstallReplicationError> {
    let Some(source) = state.extension::<ReplicaSource>() else {
        if config.restore_missing {
            tracing::warn!(
                root = %fleet.root().display(),
                "restore_missing is set but [replication] is off; there is no replica to restore \
                 a missing database from"
            );
        }
        fleet.warn_if_unreplicated(config.ownership.is_some());
        return Ok(ReplicationInstall::NoReplication);
    };
    // Keep the lock to the end. Then two installs at the same time cannot
    // both claim the source.
    let mut claimed = source
        .claimed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if fleet.replication().is_some() {
        return Err(InstallReplicationError::AlreadyReplicates);
    }
    // Replica keys hold only the tenant or the slot under the root of the
    // fleet. A second fleet of one name would write the same keys, also with
    // the same root and another template.
    let name = fleet.name().cloned();
    let base = crate::fleet_layout::replica_base(&source.settings.root, name.as_ref());
    if let Some(other) = claimed.get(&name) {
        return Err(InstallReplicationError::RootInUse {
            root: base,
            name: fleet.display_name().to_owned(),
            claimed_by: other.root.display().to_string(),
        });
    }
    if let Some((other, _)) = claimed
        .iter()
        .find(|(_, claim)| claim.root.as_path() == fleet.root())
    {
        return Err(InstallReplicationError::FleetRootShared {
            root: fleet.root().display().to_string(),
            claimed_by: other
                .as_ref()
                .map_or("default", FleetName::as_str)
                .to_owned(),
        });
    }
    let (template, listing) = replica_keys(config, &base, &claimed, fleet.display_name())?;
    if config.restore_missing && config.ownership.is_none() {
        tracing::warn!(
            fleet = fleet.display_name(),
            root = %fleet.root().display(),
            "restore_missing is on without ownership: nothing fences the previous owner, so two \
             hosts can write one database and diverge"
        );
    }
    let replication = Arc::new(
        build(state, &source, config, name.as_ref(), template)
            .map_err(InstallReplicationError::ReplicaKey)?,
    );
    fleet
        .install_replication(Arc::clone(&replication))
        .map_err(|_| InstallReplicationError::AlreadyReplicates)?;
    claimed.insert(
        name.clone(),
        Claim {
            root: fleet.root().to_path_buf(),
            listing: listing.clone(),
        },
    );
    drop(claimed);
    if let Err(e) = state.health_indicator_registry.register(
        replication_indicator(name.as_ref()),
        crate::actuator::IndicatorGroup::HealthOnly,
        replication.indicator(),
    ) {
        tracing::warn!("{e}");
    }
    replication
        .spawn_loop()
        .map_err(InstallReplicationError::Thread)?;
    tracing::info!(
        fleet = fleet.display_name(),
        prefix = %listing,
        root = %fleet.root().display(),
        engine = std::any::type_name::<E>(),
        restore_missing = config.restore_missing,
        "fleet replication is enabled"
    );
    Ok(ReplicationInstall::Installed)
}

/// The replica key template of `config` and the prefix that lists the
/// fleet under `base`. Refuses a template that breaks a rule, and a listing
/// that meets the listing of a fleet in `claimed`.
fn replica_keys(
    config: &DatabaseFleetConfig,
    base: &str,
    claimed: &BTreeMap<Option<FleetName>, Claim>,
    name: &str,
) -> Result<(Option<ReplicaKeyTemplate>, String), InstallReplicationError> {
    let template = config
        .replica_key
        .as_deref()
        .map(|raw| {
            let template = ReplicaKeyTemplate::parse(raw, config.mode)?;
            template.check_base(base)?;
            Ok(template)
        })
        .transpose()
        .map_err(InstallReplicationError::ReplicaKey)?;
    if template
        .as_ref()
        .is_some_and(|template| !template.has_base())
    {
        tracing::warn!(
            fleet = name,
            replica_key = config.replica_key.as_deref(),
            "{NO_BASE_WARNING}"
        );
    }
    let listing = crate::fleet_layout::replica_listing(base, template.as_ref());
    if let Some((other, claim)) = claimed
        .iter()
        .find(|(_, claim)| crate::fleet_layout::listings_overlap(&claim.listing, &listing))
    {
        return Err(InstallReplicationError::ReplicaKeyInUse {
            prefix: listing,
            name: name.to_owned(),
            other: claim.listing.clone(),
            claimed_by: other
                .as_ref()
                .map_or("default", FleetName::as_str)
                .to_owned(),
        });
    }
    Ok((template, listing))
}

/// The health indicator of the replication of the fleet `name`:
/// `replication:fleet` for the default fleet, `replication:fleet:<name>`
/// for a named one.
#[must_use]
pub fn replication_indicator(name: Option<&FleetName>) -> String {
    name.map_or_else(
        || FLEET_REPLICATION_INDICATOR.to_owned(),
        |name| format!("{FLEET_REPLICATION_INDICATOR}:{name}"),
    )
}

/// Builds the replication of one fleet from the source and the section. A
/// named fleet ships under its own replica base.
fn build(
    state: &AppState,
    source: &ReplicaSource,
    config: &DatabaseFleetConfig,
    name: Option<&FleetName>,
    template: Option<ReplicaKeyTemplate>,
) -> Result<FleetReplication, FleetLayoutError> {
    let restore_check_sample = if state.capabilities().restore_check {
        config.restore_check_sample
    } else {
        // The check downloads whole databases: it needs its own capability.
        0
    };
    let mut settings = source.settings.clone();
    settings.root = crate::fleet_layout::replica_base(&settings.root, name);
    let replication = FleetReplication::new(
        Arc::clone(&source.destination),
        settings,
        source.lag_alert_after,
        config.restore_missing,
        state.clock_arc(),
    )
    // The server path sets a tighter cutoff from the budget left.
    .with_final_flush(source.final_flush)
    // A deleted database's replica goes with it.
    .with_retention_after_delete(config.replica_retention_after_delete)
    .with_restore_check(source.settings.verify_interval, restore_check_sample)
    .with_entropy(state.entropy_arc())
    .with_ship_workers(config.replication_workers);
    let replication = match template {
        Some(template) => replication.with_replica_key(template)?,
        None => replication,
    };
    Ok(if let Some(control) = state.pool() {
        replication.with_tombstones(Arc::new(
            crate::db::fleet_tombstones::FleetTombstones::new(control.clone(), state.clock_arc())
                .for_fleet(name.cloned()),
        ))
    } else {
        tracing::warn!(
            "fleet replication has no control database: a failed purge of a deleted database's \
             replica is not retried"
        );
        replication
    })
}

/// An app state as core boots it with `[replication]` on: a file replica
/// in `scratch/replicas` and a control database at `scratch/control.db`.
#[cfg(test)]
pub async fn replicated_state(scratch: &std::path::Path) -> AppState {
    replicated_state_with(scratch, true).await
}

/// As [`replicated_state`]. Without `control`, the state has no control
/// database pool.
#[cfg(test)]
pub async fn replicated_state_with(scratch: &std::path::Path, control: bool) -> AppState {
    let replicas = scratch.join("replicas");
    std::fs::create_dir_all(&replicas).expect("replica directory");
    let control_url = format!("sqlite://{}", scratch.join("control.db").display());
    let pool = crate::db::create_pool(&crate::config::DatabaseConfig {
        url: Some(control_url.clone()),
        ..Default::default()
    })
    .expect("control pool")
    .expect("a control url");
    let config = crate::config::ReplicationConfig {
        enabled: true,
        path: Some(replicas.display().to_string()),
        ..crate::config::ReplicationConfig::default()
    };
    let runtime = crate::time::spawn_blocking(move || {
        crate::replication::build(
            &config,
            &control_url,
            "dev",
            None,
            Arc::new(crate::time::SystemClock),
        )
    })
    .await
    .expect("the build thread")
    .expect("a file destination builds");
    let state = if control {
        AppState::for_test().with_pool(pool)
    } else {
        AppState::for_test()
    };
    ReplicaSource::from_runtime(&runtime, Duration::from_secs(30), Duration::from_secs(5))
        .install(&state);
    state
}

#[cfg(test)]
mod tests;
