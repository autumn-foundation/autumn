//! One slot ownership for every fleet of an app (issue #3826).
//!
//! An app can run several fleets: the `SQLite` fleet of `[database.fleet]`
//! and the fleets of engine plugins. They share one [`FleetOwnership`], so a
//! slot has one owner and one epoch for every engine. A tenant's databases
//! then move between hosts together, and the `421` of one engine is the
//! `421` of all of them. [`join_ownership`] gives each fleet that
//! ownership: the first call builds it, the later calls join it. The ranges
//! are released only when every fleet that joined is ready
//! ([`DatabaseFleet::release_ownership`]).

use std::sync::Arc;

use crate::AppState;
use crate::config::FleetOwnershipConfig;
use crate::db::fleet::{DatabaseFleet, FleetError};
use crate::db::fleet_engine::FleetEngine;
use crate::db::fleet_ownership::{
    FleetOwnership, OWNERSHIP_INDICATOR, OwnerId, RefreshReport, SlotRange,
};

/// The ownership the fleets of the app share. Built by the first
/// [`join_ownership`].
#[derive(Default)]
struct SharedOwnership {
    /// Held while a fleet joins, so two fleets that join at once build one
    /// ownership.
    slot: tokio::sync::Mutex<Option<Arc<FleetOwnership>>>,
    /// The ownership once built, for readers that do not join.
    built: std::sync::OnceLock<Arc<FleetOwnership>>,
}

/// What [`join_ownership`] did.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct JoinedOwnership {
    /// The ownership the fleet now serves under.
    pub ownership: Arc<FleetOwnership>,
    /// The first claim, or the last report of the ownership the fleet
    /// joined.
    pub report: RefreshReport,
    /// This call built the ownership and registered `fleet:ownership`.
    pub built: bool,
}

/// The ownership the fleets of `state` share, once a fleet joined it.
#[must_use]
pub fn shared_ownership(state: &AppState) -> Option<Arc<FleetOwnership>> {
    state.extension::<SharedOwnership>()?.built.get().cloned()
}

fn failed(detail: impl std::fmt::Display) -> FleetError {
    FleetError::Io {
        op: "start fleet ownership",
        detail: detail.to_string(),
    }
}

/// The ranges of `config`.
fn ranges_of(config: &FleetOwnershipConfig) -> Result<Vec<SlotRange>, FleetError> {
    config
        .ranges()
        .map_err(failed)?
        .into_iter()
        .map(|(start, end)| SlotRange::new(start, end).map_err(failed))
        .collect()
}

/// Serves `fleet` under the slot ownership the fleets of the app share.
///
/// The first call builds the ownership from `config`: the store of
/// [`ownership_store`](super::ownership_store), its schema, the first claim
/// and the `fleet:ownership` indicator. A later call, for another fleet,
/// installs the same ownership. Its `config` must name the same owner and
/// the same slots: one host owns a slot for every engine.
///
/// The caller runs the fleet's
/// [`spawn_ownership`](DatabaseFleet::spawn_ownership) loop, and at shutdown
/// stops it and calls [`release_ownership`](DatabaseFleet::release_ownership).
/// The ranges are released when every fleet that joined has done so.
///
/// ```rust,ignore
/// let fleet = DatabaseFleet::with_engine(&config, DuckDbEngine::new())?
///     .named(FleetName::parse("duckdb")?)?;
/// if let Some(ownership) = &config.ownership {
///     autumn_web::fleet::join_ownership(&state, &fleet, ownership).await?;
/// }
/// ```
///
/// # Errors
///
/// [`FleetError::Io`] when the app has no ownership store, the store or
/// the config is refused, `config` does not match the shared ownership, the
/// fleet has ownership already, or a fleet that shares the ownership has
/// already voted to release it.
#[allow(
    clippy::significant_drop_tightening,
    reason = "the join holds the slot to the end, so two fleets that join at once build one \
              ownership"
)]
pub async fn join_ownership<E: FleetEngine>(
    state: &AppState,
    fleet: &DatabaseFleet<E>,
    config: &FleetOwnershipConfig,
) -> Result<JoinedOwnership, FleetError> {
    let shared = state.extension_or_insert_with(SharedOwnership::default);
    let mut slot = shared.slot.lock().await;
    let ranges = ranges_of(config)?;
    let owner = OwnerId::new(config.owner.as_str()).map_err(failed)?;
    if let Some(ownership) = slot.as_ref() {
        if ownership.owner() != &owner || ownership.ranges() != ranges.as_slice() {
            return Err(failed(format!(
                "the fleet {} names owner {owner} and slots {ranges:?}, but the fleets of this \
                 app share the ownership of owner {} and slots {:?}; every fleet of one host \
                 owns the same slots",
                fleet.display_name(),
                ownership.owner(),
                ownership.ranges(),
            )));
        }
        fleet.install_ownership(Arc::clone(ownership))?;
        tracing::info!(
            fleet = fleet.display_name(),
            owner = %ownership.owner(),
            fleets = ownership.members(),
            "fleet joined the shared slot ownership"
        );
        return Ok(JoinedOwnership {
            ownership: Arc::clone(ownership),
            report: ownership.last_report(),
            built: false,
        });
    }
    let store = super::ownership_store(state).ok_or_else(|| {
        failed("fleet ownership needs a control database or a fleet_ownership_store")
    })?;
    store.ensure_schema().await.map_err(failed)?;
    let ownership = Arc::new(
        FleetOwnership::new(
            store,
            owner,
            ranges,
            std::time::Duration::from_secs(config.lease_secs),
        )
        .map_err(failed)?,
    );
    // Claim before the first open. A range another host holds waits for its
    // lease; the loop claims it then.
    let report = fleet.start_ownership(Arc::clone(&ownership)).await?;
    tracing::info!(
        fleet = fleet.display_name(),
        owner = %ownership.owner(),
        claimed = report.claimed.len(),
        waiting = report.waiting.len(),
        failed = report.failed.len(),
        "fleet slot ownership installed"
    );
    if let Err(e) = state.health_indicator_registry.register(
        OWNERSHIP_INDICATOR,
        crate::actuator::IndicatorGroup::HealthOnly,
        ownership.indicator(),
    ) {
        tracing::warn!("{e}");
    }
    *slot = Some(Arc::clone(&ownership));
    let _ = shared.built.set(Arc::clone(&ownership));
    Ok(JoinedOwnership {
        ownership,
        report,
        built: true,
    })
}

#[cfg(test)]
mod tests;
