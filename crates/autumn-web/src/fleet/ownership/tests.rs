//! Tests of the shared slot ownership, on the test file engine.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{join_ownership, shared_ownership};
use crate::AppState;
use crate::config::{DatabaseFleetConfig, FleetOwnershipConfig};
use crate::db::fleet::DatabaseFleet;
use crate::db::fleet::test_engine::TextEngine;
use crate::db::fleet_ownership::{FleetOwnership, MemoryOwnership, OwnerId, SlotRange};
use crate::fleet_layout::{FleetMode, FleetName};

fn ownership_config(owner: &str) -> FleetOwnershipConfig {
    FleetOwnershipConfig {
        owner: owner.to_owned(),
        slots: Vec::new(),
        lease_secs: 30,
    }
}

fn config(root: &Path) -> DatabaseFleetConfig {
    DatabaseFleetConfig {
        mode: FleetMode::Tenant,
        root: root.display().to_string(),
        path: None,
        max_open: 8,
        max_resident_bytes: 0,
        min_residency: Duration::ZERO,
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        pool_size: 1,
        create_on_demand: Some(true),
        idle_close_secs: 0,
        restore_missing: false,
        ownership: Some(ownership_config("host-a")),
        replica_retention_after_delete: Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 1,
        replica_key: None,
        mmap_size: 0,
        cache_size_kib: 0,
    }
}

fn fleet(root: &Path, name: Option<&str>) -> DatabaseFleet<TextEngine> {
    let fleet = DatabaseFleet::with_engine(&config(root), TextEngine::new(1)).unwrap();
    match name {
        Some(name) => fleet.named(FleetName::parse(name).unwrap()).unwrap(),
        None => fleet,
    }
}

/// An app state whose fleets keep ownership in `store`.
fn state(store: &Arc<MemoryOwnership>) -> AppState {
    let state = AppState::for_test();
    crate::fleet::install_ownership_store(&state, Arc::clone(store) as _);
    state
}

fn store() -> Arc<MemoryOwnership> {
    Arc::new(MemoryOwnership::new(Arc::new(crate::time::SystemClock)))
}

/// Whether another host can claim every slot now: the ranges were released.
async fn another_host_claims(store: &Arc<MemoryOwnership>) -> bool {
    let other = FleetOwnership::new(
        Arc::clone(store) as _,
        OwnerId::new("host-b").unwrap(),
        vec![SlotRange::new(0, crate::sharding::SLOT_COUNT - 1).unwrap()],
        Duration::from_secs(30),
    )
    .unwrap();
    !other.refresh().await.claimed.is_empty()
}

/// Issue #3826: two fleets serve under one ownership, so a slot has one
/// owner and one epoch for both engines.
#[tokio::test]
async fn two_fleets_share_one_ownership() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store();
    let state = state(&store);
    let sqlite = fleet(&tmp.path().join("sqlite"), None);
    let duck = fleet(&tmp.path().join("duckdb"), Some("duckdb"));

    let first = join_ownership(&state, &sqlite, &ownership_config("host-a"))
        .await
        .unwrap();
    let second = join_ownership(&state, &duck, &ownership_config("host-a"))
        .await
        .unwrap();

    assert!(first.built);
    assert!(!second.built);
    assert!(Arc::ptr_eq(&first.ownership, &second.ownership));
    assert!(Arc::ptr_eq(
        &first.ownership,
        &shared_ownership(&state).expect("published")
    ));
    assert_eq!(first.ownership.members(), 2);
    assert!(!first.report.claimed.is_empty());
    let key = duck.key_for("acme").unwrap();
    assert!(sqlite.owns(&key) && duck.owns(&key));
    assert_eq!(
        sqlite.ownership().unwrap().epoch_for(key.routing_slot()),
        duck.ownership().unwrap().epoch_for(key.routing_slot())
    );
    assert!(
        state
            .health_indicator_registry()
            .contains(crate::db::fleet_ownership::OWNERSHIP_INDICATOR)
    );
    // Two loops refresh at once: the epoch does not move.
    let before = first.ownership.epoch_for(key.routing_slot());
    let (a, b) = tokio::join!(first.ownership.refresh(), second.ownership.refresh());
    assert!(a.failed.is_empty() && b.failed.is_empty());
    assert_eq!(first.ownership.epoch_for(key.routing_slot()), before);
}

/// A fleet that names other slots or another owner is refused: one host
/// owns a slot for every engine.
#[tokio::test]
async fn a_fleet_with_other_slots_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store();
    let state = state(&store);
    let sqlite = fleet(&tmp.path().join("sqlite"), None);
    join_ownership(&state, &sqlite, &ownership_config("host-a"))
        .await
        .unwrap();
    let duck = fleet(&tmp.path().join("duckdb"), Some("duckdb"));

    let error = join_ownership(&state, &duck, &ownership_config("host-z"))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("host-z"), "{error}");
    assert!(duck.ownership().is_none(), "nothing installed");
}

/// The last fleet's vote releases. Before it, the ranges stay held.
#[tokio::test]
async fn the_ranges_are_released_after_every_fleet_is_ready() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store();
    let state = state(&store);
    let sqlite = fleet(&tmp.path().join("sqlite"), None);
    let duck = fleet(&tmp.path().join("duckdb"), Some("duckdb"));
    join_ownership(&state, &sqlite, &ownership_config("host-a"))
        .await
        .unwrap();
    join_ownership(&state, &duck, &ownership_config("host-a"))
        .await
        .unwrap();

    assert!(
        !sqlite.release_ownership().await,
        "the other fleet has not voted"
    );
    assert!(!another_host_claims(&store).await, "still held");
    assert!(!sqlite.release_ownership().await, "one vote per fleet");
    assert!(duck.release_ownership().await, "the last vote releases");
    assert!(another_host_claims(&store).await);
}

/// One fleet that is not ready keeps the ranges for every fleet: they lapse.
#[tokio::test]
async fn one_fleet_not_ready_keeps_the_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store();
    let state = state(&store);
    let sqlite = fleet(&tmp.path().join("sqlite"), None);
    let duck_root = tmp.path().join("duckdb");
    let duck = fleet(&duck_root, Some("duckdb"));
    // A second process on the duckdb volume: it holds the shared lock.
    let other_process = fleet(&duck_root, Some("duckdb"));
    for fleet in [&sqlite, &duck] {
        join_ownership(&state, fleet, &ownership_config("host-a"))
            .await
            .unwrap();
    }
    other_process
        .install_ownership(shared_ownership(&state).unwrap())
        .unwrap();

    assert!(!sqlite.release_ownership().await);
    assert!(!duck.release_ownership().await, "another process serves");
    assert!(!other_process.release_ownership().await, "the veto holds");
    assert!(!another_host_claims(&store).await, "the ranges lapse");
}

/// No fleet joins after the first vote: it would not be counted.
#[tokio::test]
async fn no_fleet_joins_after_the_first_vote() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store();
    let state = state(&store);
    let sqlite = fleet(&tmp.path().join("sqlite"), None);
    let duck = fleet(&tmp.path().join("duckdb"), Some("duckdb"));
    let late = fleet(&tmp.path().join("late"), Some("late"));
    for fleet in [&sqlite, &duck] {
        join_ownership(&state, fleet, &ownership_config("host-a"))
            .await
            .unwrap();
    }
    assert!(!sqlite.release_ownership().await);

    let error = join_ownership(&state, &late, &ownership_config("host-a"))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("voted"), "{error}");
    assert!(late.ownership().is_none());
}

/// One fleet alone keeps the old rule: its ready vote releases.
#[tokio::test]
async fn one_fleet_releases_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let store = store();
    let state = state(&store);
    let sqlite = fleet(&tmp.path().join("sqlite"), None);
    join_ownership(&state, &sqlite, &ownership_config("host-a"))
        .await
        .unwrap();

    assert!(sqlite.release_ownership().await);
    assert!(another_host_claims(&store).await);
}

/// Named fleets of one engine resolve by their names.
#[tokio::test]
async fn named_fleets_of_one_engine_resolve_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let state = AppState::for_test();
    let hot = fleet(&tmp.path().join("hot"), Some("hot"));
    let cold = fleet(&tmp.path().join("cold"), Some("cold"));
    crate::fleet::insert_fleet(&state, hot.clone()).unwrap();
    assert_eq!(
        crate::fleet::fleet_of::<TextEngine>(&state).and_then(|fleet| fleet.name().cloned()),
        Some(FleetName::parse("hot").unwrap()),
        "one named fleet is the fleet of its engine"
    );
    crate::fleet::insert_fleet(&state, cold.clone()).unwrap();
    assert!(
        crate::fleet::fleet_of::<TextEngine>(&state).is_none(),
        "two named fleets need a name"
    );
    assert!(crate::fleet::insert_fleet(&state, cold.clone()).is_err());

    let lease = crate::fleet::resolve_key_named::<TextEngine>(
        &state,
        &FleetName::parse("cold").unwrap(),
        "acme",
    )
    .await
    .unwrap();
    TextEngine::write(lease.handle(), "cold row").unwrap();
    drop(lease);

    let key = cold.key_for("acme").unwrap();
    assert!(cold.exists(&key));
    assert!(!hot.exists(&key), "the other fleet is untouched");
    assert_eq!(
        crate::fleet::fleet_names::<TextEngine>(&state),
        [
            FleetName::parse("cold").unwrap(),
            FleetName::parse("hot").unwrap()
        ]
    );
    let missing = crate::fleet::resolve_key_named::<TextEngine>(
        &state,
        &FleetName::parse("warm").unwrap(),
        "acme",
    )
    .await
    .unwrap_err();
    assert!(matches!(
        missing,
        crate::db::fleet::FleetError::NoFleet { .. }
    ));
    let default = fleet(&tmp.path().join("default"), None);
    crate::fleet::insert_fleet(&state, default).unwrap();
    assert!(
        crate::fleet::fleet_of::<TextEngine>(&state)
            .unwrap()
            .name()
            .is_none()
    );
    hot.close_all().await;
    cold.close_all().await;
}
