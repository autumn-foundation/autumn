//! Tests of the boot-time installer, on the test file engine.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{
    InstallReplicationError, NO_BASE_WARNING, ReplicationInstall, install_replication,
    replicated_state, replicated_state_with,
};
use crate::AppState;
use crate::config::{DatabaseFleetConfig, FleetOwnershipConfig};
use crate::db::fleet::test_engine::{TextEngine, Warnings};
use crate::db::fleet::{DatabaseFleet, UNREPLICATED_WARNING};
use crate::db::fleet_ownership::{FleetOwnership, MemoryOwnership, OwnerId, SlotRange};
use crate::db::fleet_replication::{FLEET_REPLICATION_INDICATOR, FleetReplication};
use crate::fleet_layout::{FleetMode, FleetName, ReplicaKeyTemplate};

const HOUR: Duration = Duration::from_hours(1);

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
        ownership: None,
        replica_retention_after_delete: Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 1,
        replica_key: None,
        mmap_size: 0,
        cache_size_kib: 0,
    }
}

fn owned(root: &Path) -> DatabaseFleetConfig {
    DatabaseFleetConfig {
        ownership: Some(FleetOwnershipConfig {
            owner: "host-a".to_owned(),
            slots: Vec::new(),
            lease_secs: 30,
        }),
        ..config(root)
    }
}

/// A fleet of the text engine. `every`: `Generations` with this interval,
/// else `Rebuild`.
fn fleet(config: &DatabaseFleetConfig, every: Option<Duration>) -> DatabaseFleet<TextEngine> {
    let mut engine = TextEngine::new(100);
    engine.every = every;
    DatabaseFleet::with_engine(config, engine).unwrap()
}

fn stop(fleet: &DatabaseFleet<TextEngine>) {
    if let Some(replication) = fleet.replication() {
        replication.stop();
    }
}

#[tokio::test]
async fn the_installer_applies_the_fleet_section() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let config = DatabaseFleetConfig {
        restore_missing: true,
        replica_retention_after_delete: HOUR,
        restore_check_sample: 3,
        replication_workers: 7,
        ..owned(&tmp.path().join("fleet"))
    };
    let fleet = fleet(&config, Some(HOUR));

    let outcome = install_replication(&state, &fleet, &config).unwrap();

    assert_eq!(outcome, ReplicationInstall::Installed);
    let replication = fleet.replication().expect("the fleet replicates");
    assert!(replication.restores_missing());
    assert_eq!(replication.retention_after_delete(), HOUR);
    assert_eq!(replication.ship_workers(), 7);
    assert_eq!(replication.final_flush(), Duration::from_secs(5));
    assert!(
        replication.tombstones().is_some(),
        "on the control database"
    );
    assert_eq!(
        replication.restore_check().map(|(_, sample)| sample),
        state.capabilities().restore_check.then_some(3)
    );
    assert!(
        state
            .health_indicator_registry()
            .contains(FLEET_REPLICATION_INDICATOR)
    );
    stop(&fleet);
}

#[tokio::test]
async fn a_second_install_on_one_fleet_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let config = config(&tmp.path().join("fleet"));
    let fleet = fleet(&config, Some(HOUR));
    assert_eq!(
        install_replication(&state, &fleet, &config).unwrap(),
        ReplicationInstall::Installed
    );

    let again = install_replication(&state, &fleet, &config).unwrap_err();

    assert!(
        matches!(again, InstallReplicationError::AlreadyReplicates),
        "{again}"
    );
    stop(&fleet);
}

#[tokio::test]
async fn a_second_fleet_on_one_replica_root_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let first_config = config(&tmp.path().join("first"));
    let first = fleet(&first_config, Some(HOUR));
    assert_eq!(
        install_replication(&state, &first, &first_config).unwrap(),
        ReplicationInstall::Installed
    );
    let second_config = config(&tmp.path().join("second"));
    let second = fleet(&second_config, Some(HOUR));

    let error = install_replication(&state, &second, &second_config).unwrap_err();

    assert!(
        matches!(error, InstallReplicationError::RootInUse { .. }),
        "{error}"
    );
    assert!(second.replication().is_none(), "nothing installed");
    assert!(
        first.replication().is_some(),
        "the first fleet keeps its replica"
    );
    stop(&first);
}

#[tokio::test]
async fn a_second_fleet_on_the_same_root_with_another_template_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let root = tmp.path().join("fleet");
    let primary_config = DatabaseFleetConfig {
        path: Some("{tenant}/primary.db".to_owned()),
        ..config(&root)
    };
    let primary = fleet(&primary_config, Some(HOUR));
    assert_eq!(
        install_replication(&state, &primary, &primary_config).unwrap(),
        ReplicationInstall::Installed
    );
    let analytics_config = DatabaseFleetConfig {
        path: Some("{tenant}/analytics.db".to_owned()),
        ..config(&root)
    };
    let analytics = fleet(&analytics_config, Some(HOUR));

    let error = install_replication(&state, &analytics, &analytics_config).unwrap_err();

    assert!(
        matches!(error, InstallReplicationError::RootInUse { .. }),
        "{error}"
    );
    assert!(analytics.replication().is_none(), "nothing installed");
    stop(&primary);
}

#[tokio::test]
async fn with_replication_off_nothing_is_installed() {
    let tmp = tempfile::tempdir().unwrap();
    let config = config(&tmp.path().join("fleet"));
    let fleet = fleet(&config, Some(HOUR));

    let outcome = install_replication(&AppState::for_test(), &fleet, &config).unwrap();

    assert_eq!(outcome, ReplicationInstall::NoReplication);
    assert!(fleet.replication().is_none());
}

#[tokio::test]
async fn ownership_and_no_replica_logs_one_warning_at_boot() {
    let tmp = tempfile::tempdir().unwrap();
    let config = owned(&tmp.path().join("fleet"));
    let fleet = fleet(&config, Some(HOUR));
    let state = AppState::for_test();

    let warnings = Warnings::capture();
    for _ in 0..2 {
        let _ = install_replication(&state, &fleet, &config).unwrap();
    }

    assert!(fleet.unreplicated_warned());
    assert_eq!(warnings.matching(UNREPLICATED_WARNING), 1, "{warnings:?}");
}

#[tokio::test]
async fn no_ownership_or_a_rebuild_engine_logs_no_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let plain_config = config(&tmp.path().join("plain"));
    let plain = fleet(&plain_config, Some(HOUR));
    let rebuild_config = owned(&tmp.path().join("rebuild"));
    let rebuild = fleet(&rebuild_config, None);
    let state = AppState::for_test();

    let warnings = Warnings::capture();
    let _ = install_replication(&state, &plain, &plain_config).unwrap();
    let _ = install_replication(&state, &rebuild, &rebuild_config).unwrap();

    assert!(!plain.unreplicated_warned());
    assert!(!rebuild.unreplicated_warned());
    assert_eq!(warnings.matching(UNREPLICATED_WARNING), 0, "{warnings:?}");
}

#[tokio::test]
async fn an_installed_replica_logs_no_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let config = owned(&tmp.path().join("fleet"));
    let fleet = fleet(&config, Some(HOUR));

    let warnings = Warnings::capture();
    let _ = install_replication(&state, &fleet, &config).unwrap();
    let ownership = Arc::new(
        FleetOwnership::new(
            Arc::new(MemoryOwnership::new(Arc::new(crate::time::SystemClock))),
            OwnerId::new("host-a").unwrap(),
            vec![SlotRange::ALL],
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    fleet.start_ownership(ownership).await.unwrap();
    let key = fleet.key_for("acme").unwrap();
    drop(fleet.open(&key).await.unwrap());

    assert!(!fleet.unreplicated_warned());
    assert_eq!(warnings.matching(UNREPLICATED_WARNING), 0, "{warnings:?}");
    fleet.close_all().await;
    stop(&fleet);
}

#[tokio::test]
async fn a_fleet_replicated_by_hand_is_refused_and_leaves_the_source_free() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let by_hand_config = config(&tmp.path().join("by-hand"));
    let by_hand = fleet(&by_hand_config, Some(HOUR));
    let replicas: Arc<dyn crate::replication::ReplicaDestination> = Arc::new(
        crate::replication::FileDestination::new(tmp.path().join("own-replicas")).unwrap(),
    );
    let own = Arc::new(FleetReplication::new(
        replicas,
        crate::replication::ReplicationSettings {
            database_path: std::path::PathBuf::new(),
            root: "app/own".to_owned(),
            sync_interval: Duration::from_secs(1),
            snapshot_interval: HOUR,
            max_wal_bytes: 4 * 1024 * 1024,
            retention: HOUR,
            verify_interval: None,
        },
        Duration::from_secs(30),
        false,
        Arc::new(crate::time::SystemClock),
    ));
    assert!(by_hand.install_replication(own).is_ok());

    let error = install_replication(&state, &by_hand, &by_hand_config).unwrap_err();

    assert!(
        matches!(error, InstallReplicationError::AlreadyReplicates),
        "{error}"
    );
    let next_config = config(&tmp.path().join("next"));
    let next = fleet(&next_config, Some(HOUR));
    assert_eq!(
        install_replication(&state, &next, &next_config).unwrap(),
        ReplicationInstall::Installed,
        "the source is still free"
    );
    stop(&next);
}

#[tokio::test]
async fn restore_missing_with_replication_off_warns() {
    let tmp = tempfile::tempdir().unwrap();
    let config = DatabaseFleetConfig {
        restore_missing: true,
        ..config(&tmp.path().join("fleet"))
    };
    let fleet = fleet(&config, Some(HOUR));

    let warnings = Warnings::capture();
    let outcome = install_replication(&AppState::for_test(), &fleet, &config).unwrap();

    assert_eq!(outcome, ReplicationInstall::NoReplication);
    assert_eq!(
        warnings.matching("no replica to restore"),
        1,
        "{warnings:?}"
    );
}

#[tokio::test]
async fn restore_missing_without_ownership_warns() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let config = DatabaseFleetConfig {
        restore_missing: true,
        ..config(&tmp.path().join("fleet"))
    };
    let fleet = fleet(&config, Some(HOUR));

    let warnings = Warnings::capture();
    let outcome = install_replication(&state, &fleet, &config).unwrap();

    assert_eq!(outcome, ReplicationInstall::Installed);
    assert_eq!(warnings.matching("nothing fences"), 1, "{warnings:?}");
    stop(&fleet);
}

#[tokio::test]
async fn with_no_control_database_the_replica_has_no_tombstones() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state_with(tmp.path(), false).await;
    let config = config(&tmp.path().join("fleet"));
    let fleet = fleet(&config, Some(HOUR));

    let warnings = Warnings::capture();
    let outcome = install_replication(&state, &fleet, &config).unwrap();

    assert_eq!(outcome, ReplicationInstall::Installed);
    let replication = fleet.replication().expect("the fleet replicates");
    assert!(replication.tombstones().is_none());
    assert_eq!(warnings.matching("no control database"), 1, "{warnings:?}");
    stop(&fleet);
}

#[test]
fn the_errors_name_the_cause() {
    let root_in_use = InstallReplicationError::RootInUse {
        root: "app/dev".to_owned(),
        name: "default".to_owned(),
        claimed_by: "/var/fleet".to_owned(),
    };
    assert!(root_in_use.to_string().contains("named"), "{root_in_use}");
    let shared = InstallReplicationError::FleetRootShared {
        root: "/var/fleet".to_owned(),
        claimed_by: "duckdb".to_owned(),
    };
    assert!(shared.to_string().contains("duckdb"), "{shared}");
    assert!(shared.to_string().contains("/var/fleet"), "{shared}");
    assert!(
        root_in_use.to_string().contains("/var/fleet"),
        "{root_in_use}"
    );
    assert!(root_in_use.to_string().contains("app/dev"), "{root_in_use}");
    let thread = InstallReplicationError::Thread(std::io::Error::other("no threads"));
    assert!(
        std::error::Error::source(&thread).is_some(),
        "the cause is the source"
    );
    assert!(
        !thread.to_string().contains("no threads"),
        "not twice: {thread}"
    );
}

fn duckdb() -> FleetName {
    FleetName::parse("duckdb").unwrap()
}

/// Writes `value` to the database of `tenant` and ships it.
async fn write_and_ship(fleet: &DatabaseFleet<TextEngine>, tenant: &str, value: &str) {
    let key = fleet.key_for(tenant).unwrap();
    let db = fleet.open(&key).await.unwrap();
    TextEngine::write(db.handle(), value).unwrap();
    drop(db);
    fleet.ship_now(&key).await.unwrap();
}

/// The objects under the replica of `tenant` in `fleet`.
fn objects(fleet: &DatabaseFleet<TextEngine>, tenant: &str) -> Vec<String> {
    let replication = fleet.replication().expect("the fleet replicates");
    let key = fleet.key_for(tenant).unwrap();
    replication
        .destination()
        .list(&format!("{}/", replication.root_for(&key)))
        .unwrap()
}

/// The control root of `state`: the root of a default fleet with the
/// default layout, less `/fleet/tenant/acme`.
fn control_root(state: &AppState, dir: &Path) -> String {
    let config = config(dir);
    let fleet = fleet(&config, Some(HOUR));
    install_replication(state, &fleet, &config).unwrap();
    let key = fleet.key_for("acme").unwrap();
    let root = fleet.replication().unwrap().root_for(&key);
    stop(&fleet);
    root.strip_suffix("/fleet/tenant/acme").unwrap().to_owned()
}

/// The installer puts every key of a database under `replica_key`.
#[tokio::test]
async fn the_installer_applies_the_replica_key() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let control = control_root(&state, &tmp.path().join("probe"));
    let config = DatabaseFleetConfig {
        replica_key: Some("{base}/tenants/{tenant}".to_owned()),
        ..config(&tmp.path().join("fleet"))
    };
    let fleet = fleet(&config, Some(HOUR)).named(duckdb()).unwrap();
    install_replication(&state, &fleet, &config).unwrap();
    let replication = fleet.replication().unwrap();
    assert_eq!(
        replication.replica_key().map(ReplicaKeyTemplate::as_str),
        Some("{base}/tenants/{tenant}")
    );
    let key = fleet.key_for("acme").unwrap();
    let root = format!("{control}/fleets/duckdb/tenants/acme");
    assert_eq!(replication.root_for(&key), root);
    write_and_ship(&fleet, "acme", "row").await;
    let destination = replication.destination();
    assert!(!destination.list(&format!("{root}/")).unwrap().is_empty());
    assert!(
        destination
            .list(&format!("{control}/fleets/duckdb/fleet/"))
            .unwrap()
            .is_empty(),
        "nothing ships under the default layout"
    );
    fleet.close_all().await;
    stop(&fleet);
}

/// A slot template. A constant, so the placeholder does not read as a format
/// argument.
const SLOT_TEMPLATE: &str = "{base}/slots/{slot}";

/// A slot fleet ships under a `{slot}` template and restores from it.
#[tokio::test]
async fn a_slot_fleet_ships_and_restores_under_its_replica_key() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let config = DatabaseFleetConfig {
        mode: FleetMode::Slot,
        replica_key: Some(SLOT_TEMPLATE.to_owned()),
        ..config(&tmp.path().join("fleet"))
    };
    let fleet = fleet(&config, Some(HOUR));
    install_replication(&state, &fleet, &config).unwrap();
    let key = fleet.key_for("acme").unwrap();
    let crate::fleet_layout::FleetDbKey::Slot(slot) = key else {
        panic!("a slot fleet gives slot keys");
    };
    let root = fleet.replication().unwrap().root_for(&key);
    assert!(root.ends_with(&format!("/slots/{slot:05}")), "{root}");
    write_and_ship(&fleet, "acme", "slot row").await;
    assert!(!objects(&fleet, "acme").is_empty());
    fleet.close(&key).await;
    // The restore finds the replica only under the template root.
    fleet.restore_latest(&key).await.unwrap();
    let db = fleet.open(&key).await.unwrap();
    assert_eq!(TextEngine::read(db.handle()).unwrap(), ["slot row"]);
    drop(db);
    fleet.close_all().await;
    stop(&fleet);
}

/// A named fleet cannot put its roots in the keys of the control database,
/// also with a template without `{base}`.
#[tokio::test]
async fn a_named_fleet_cannot_use_the_control_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let control = control_root(&state, &tmp.path().join("sqlite"));
    for raw in [
        format!("{control}/generations/{{tenant}}"),
        format!("{control}/epochs/{{tenant}}"),
    ] {
        let config = DatabaseFleetConfig {
            replica_key: Some(raw.clone()),
            ..config(&tmp.path().join("duckdb"))
        };
        let named = fleet(&config, Some(HOUR)).named(duckdb()).unwrap();
        let error = install_replication(&state, &named, &config).unwrap_err();
        assert!(
            matches!(error, InstallReplicationError::ReplicaKey(_)),
            "{raw}: {error}"
        );
    }
}

/// A `replica_key` that breaks a rule stops the install.
#[tokio::test]
async fn the_installer_refuses_an_invalid_replica_key() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let config = DatabaseFleetConfig {
        replica_key: Some("{base}/{tenant}".to_owned()),
        ..config(&tmp.path().join("fleet"))
    };
    let fleet = fleet(&config, Some(HOUR));
    let error = install_replication(&state, &fleet, &config).unwrap_err();
    assert!(
        matches!(error, InstallReplicationError::ReplicaKey(_)),
        "{error}"
    );
    assert!(fleet.replication().is_none());
}

/// Two fleets whose replica keys can meet are refused, also with other
/// names.
#[tokio::test]
async fn two_fleets_with_overlapping_replica_keys_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let shared = Some("shared/tenants/{tenant}".to_owned());
    let first_config = DatabaseFleetConfig {
        replica_key: shared.clone(),
        ..config(&tmp.path().join("sqlite"))
    };
    let first = fleet(&first_config, Some(HOUR));
    let second_config = DatabaseFleetConfig {
        replica_key: shared,
        ..config(&tmp.path().join("duckdb"))
    };
    let second = fleet(&second_config, Some(HOUR)).named(duckdb()).unwrap();
    install_replication(&state, &first, &first_config).unwrap();
    let error = install_replication(&state, &second, &second_config).unwrap_err();
    assert!(
        matches!(error, InstallReplicationError::ReplicaKeyInUse { .. }),
        "{error}"
    );
    assert!(error.to_string().contains("shared/tenants/"), "{error}");
    assert!(second.replication().is_none());

    // One prefix under the other is refused too.
    let third_config = DatabaseFleetConfig {
        replica_key: Some("shared/tenants/x/{tenant}".to_owned()),
        ..config(&tmp.path().join("third"))
    };
    let third = fleet(&third_config, Some(HOUR))
        .named(FleetName::parse("third").unwrap())
        .unwrap();
    let error = install_replication(&state, &third, &third_config).unwrap_err();
    assert!(
        matches!(error, InstallReplicationError::ReplicaKeyInUse { .. }),
        "{error}"
    );
    stop(&first);
}

/// One `{base}` template on two fleets gives each fleet its own keys.
#[tokio::test]
async fn one_base_template_on_two_fleets_installs() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let template = Some("{base}/tenants/{tenant}".to_owned());
    let first_config = DatabaseFleetConfig {
        replica_key: template.clone(),
        ..config(&tmp.path().join("sqlite"))
    };
    let first = fleet(&first_config, Some(HOUR));
    let second_config = DatabaseFleetConfig {
        replica_key: template,
        ..config(&tmp.path().join("duckdb"))
    };
    let second = fleet(&second_config, Some(HOUR)).named(duckdb()).unwrap();
    install_replication(&state, &first, &first_config).unwrap();
    install_replication(&state, &second, &second_config).unwrap();
    let key = first.key_for("acme").unwrap();
    assert_ne!(
        first.replication().unwrap().root_for(&key),
        second.replication().unwrap().root_for(&key)
    );
    stop(&first);
    stop(&second);
}

/// A template without `{base}` logs one warning at boot. A template with
/// `{base}` logs none.
#[tokio::test]
async fn a_replica_key_without_base_logs_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let based_config = DatabaseFleetConfig {
        replica_key: Some("{base}/tenants/{tenant}".to_owned()),
        ..config(&tmp.path().join("based"))
    };
    let based = fleet(&based_config, Some(HOUR));
    let warnings = Warnings::capture();
    install_replication(&state, &based, &based_config).unwrap();
    assert_eq!(warnings.matching(NO_BASE_WARNING), 0, "{warnings:?}");

    let plain_config = DatabaseFleetConfig {
        replica_key: Some("legacy/tenants/{tenant}".to_owned()),
        ..config(&tmp.path().join("plain"))
    };
    let plain = fleet(&plain_config, Some(HOUR)).named(duckdb()).unwrap();
    install_replication(&state, &plain, &plain_config).unwrap();
    assert_eq!(warnings.matching(NO_BASE_WARNING), 1, "{warnings:?}");
    stop(&based);
    stop(&plain);
}

/// Issue #3826: the default fleet and a named fleet replicate side by side.
/// Each one ships under its own keys and reports its own health.
#[tokio::test]
async fn a_named_fleet_replicates_next_to_the_default_fleet() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let first_config = config(&tmp.path().join("sqlite"));
    let first = fleet(&first_config, Some(HOUR));
    let second_config = config(&tmp.path().join("duckdb"));
    let second = fleet(&second_config, Some(HOUR)).named(duckdb()).unwrap();

    assert_eq!(
        install_replication(&state, &first, &first_config).unwrap(),
        ReplicationInstall::Installed
    );
    assert_eq!(
        install_replication(&state, &second, &second_config).unwrap(),
        ReplicationInstall::Installed
    );

    let key = second.key_for("acme").unwrap();
    let first_root = first.replication().unwrap().root_for(&key);
    let second_root = second.replication().unwrap().root_for(&key);
    assert!(first_root.ends_with("/fleet/tenant/acme"), "{first_root}");
    assert!(
        second_root.ends_with("/fleets/duckdb/fleet/tenant/acme"),
        "{second_root}"
    );
    write_and_ship(&first, "acme", "sqlite row").await;
    write_and_ship(&second, "acme", "duckdb row").await;
    let first_objects = objects(&first, "acme");
    let second_objects = objects(&second, "acme");
    assert!(!first_objects.is_empty() && !second_objects.is_empty());
    assert!(
        first_objects
            .iter()
            .all(|object| !object.contains("/fleets/")),
        "the default fleet lists none of the named fleet's objects: {first_objects:?}"
    );
    assert!(
        second_objects
            .iter()
            .all(|object| object.contains("/fleets/duckdb/")),
        "{second_objects:?}"
    );
    let health = state.health_indicator_registry();
    assert!(health.contains(FLEET_REPLICATION_INDICATOR));
    assert!(health.contains(&format!("{FLEET_REPLICATION_INDICATOR}:duckdb")));
    first.close_all().await;
    second.close_all().await;
    stop(&first);
    stop(&second);
}

/// Two fleets of one name still collide, also when both have a name.
#[tokio::test]
async fn two_fleets_of_one_name_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let first_config = config(&tmp.path().join("first"));
    let first = fleet(&first_config, Some(HOUR)).named(duckdb()).unwrap();
    install_replication(&state, &first, &first_config).unwrap();
    let second_config = config(&tmp.path().join("second"));
    let second = fleet(&second_config, Some(HOUR)).named(duckdb()).unwrap();

    let error = install_replication(&state, &second, &second_config).unwrap_err();

    match &error {
        InstallReplicationError::RootInUse { root, name, .. } => {
            assert_eq!(name, "duckdb");
            assert!(root.ends_with("/fleets/duckdb"), "{root}");
        }
        other => panic!("{other}"),
    }
    assert!(second.replication().is_none(), "nothing installed");
    stop(&first);
}

/// Two names on one fleet root are refused: the fleets would open each
/// other's files.
#[tokio::test]
async fn two_names_on_one_fleet_root_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let root = tmp.path().join("fleet");
    let first_config = config(&root);
    let first = fleet(&first_config, Some(HOUR));
    install_replication(&state, &first, &first_config).unwrap();
    let second = fleet(&first_config, Some(HOUR)).named(duckdb()).unwrap();

    let error = install_replication(&state, &second, &first_config).unwrap_err();

    assert!(
        matches!(&error, InstallReplicationError::FleetRootShared { claimed_by, .. } if claimed_by == "default"),
        "{error}"
    );
    assert!(second.replication().is_none(), "nothing installed");
    stop(&first);
}

/// A delete in a named fleet leaves the database of the same tenant in the
/// default fleet alone: its tombstone, its replica and its file.
#[tokio::test]
async fn a_delete_in_one_fleet_leaves_the_other_fleet_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let state = replicated_state(tmp.path()).await;
    let first_config = config(&tmp.path().join("sqlite"));
    let first = fleet(&first_config, Some(HOUR));
    let second_config = config(&tmp.path().join("duckdb"));
    let second = fleet(&second_config, Some(HOUR)).named(duckdb()).unwrap();
    install_replication(&state, &first, &first_config).unwrap();
    install_replication(&state, &second, &second_config).unwrap();
    write_and_ship(&first, "acme", "kept").await;
    write_and_ship(&second, "acme", "deleted").await;
    let key = second.key_for("acme").unwrap();
    let kept = objects(&first, "acme");

    assert!(second.delete(&key).await.unwrap());
    let report = second.purge_deleted_replicas().await;

    assert_eq!(report.failed, 0, "{report:?}");
    assert!(
        objects(&second, "acme").is_empty(),
        "the named replica is purged"
    );
    assert_eq!(objects(&first, "acme"), kept, "the default replica stays");
    assert!(first.exists(&key), "the default fleet's file stays");
    let first_tombstones = first.replication().unwrap().tombstones().unwrap();
    let second_tombstones = second.replication().unwrap().tombstones().unwrap();
    assert!(first_tombstones.get(&key.name()).await.unwrap().is_none());
    assert!(
        first_tombstones
            .list_after(None, 10)
            .await
            .unwrap()
            .is_empty(),
        "the default fleet lists no row of the named fleet"
    );
    assert_eq!(second_tombstones.fleet(), Some(&duckdb()));
    first.close_all().await;
    stop(&first);
    stop(&second);
}
