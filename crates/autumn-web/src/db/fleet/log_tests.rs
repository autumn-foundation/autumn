//! Tests of log shipping and restore, run on [`TextEngine`] in
//! `ShipMode::Log`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::generations::{self, Manifest, RemoteRecord};
use super::generations_tests::{
    HOUR, Host, acme, complete, host_with, install, objects, own, read, replication_on, tick, write,
};
use super::test_engine::TextEngine;
use crate::db::fleet_engine::LogPosition;
use crate::db::fleet_ownership::MemoryOwnership;
use crate::fleet_layout::FleetDbKey;

/// An engine in `Log` mode. The worker ships every hour and a base is due
/// every two: the tests ship with `ship_now` and `close`.
fn log_engine() -> TextEngine {
    let mut engine = TextEngine::new(100);
    engine.every = Some(HOUR);
    engine.log = Some(2 * HOUR);
    engine
}

fn host(dir: &Path, volume: &str, restore_missing: bool) -> Host {
    host_with(
        dir,
        volume,
        "control.db",
        log_engine(),
        restore_missing,
        Duration::ZERO,
    )
}

/// The manifest of generation `id` of `key`.
fn manifest(host: &Host, key: &FleetDbKey, id: &str) -> Manifest {
    let root = host.replication.root_for(key);
    let body = host
        .replication
        .destination()
        .get(&generations::manifest_key(&root, id))
        .unwrap();
    generations::read_manifest(&body, id).unwrap()
}

/// The log records of generation `id` of `key`, in position order.
fn records(host: &Host, key: &FleetDbKey, id: &str) -> Vec<RemoteRecord> {
    let root = host.replication.root_for(key);
    let mut records = generations::log_records(&root, id, &objects(host, key));
    records.sort_by_key(|record| record.from);
    records
}

/// The newest complete generation of `key`.
fn newest(host: &Host, key: &FleetDbKey) -> String {
    complete(host, key).pop().expect("a base generation")
}

fn spans(records: &[RemoteRecord]) -> Vec<(u64, u64)> {
    records
        .iter()
        .map(|record| (record.from.get(), record.through.get()))
        .collect()
}

#[tokio::test]
async fn tick_all_ships_a_base_then_the_log_of_an_open_database() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    tick(&a).await;
    let base = newest(&a, &key);
    assert!(records(&a, &key, &base).is_empty());
    write(&a, &key, "note").await;
    tick(&a).await;
    assert_eq!(newest(&a, &key), base, "no new base is due");
    assert_eq!(records(&a, &key, &base).len(), 1);
    a.fleet.close_all().await;
}

#[tokio::test]
async fn the_first_ship_is_a_base_and_a_write_after_it_ships_one_record() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    let base = a.fleet.ship_now(&key).await.unwrap();
    let id = base.generation.expect("the first ship is a base");
    assert_eq!(manifest(&a, &key, &id).log, Some(LogPosition::new(1)));
    assert_eq!(a.fleet.engine().shipped_through.load(Ordering::Acquire), 1);

    write(&a, &key, "ship").await;
    let record = a.fleet.ship_now(&key).await.unwrap();
    assert_eq!(record.generation, None, "a record is not a new base");
    assert_eq!(record.shipped, 1);
    assert_eq!(record.bytes, 5, "only the new value ships");
    assert_eq!(complete(&a, &key), std::slice::from_ref(&id));
    assert_eq!(spans(&records(&a, &key, &id)), [(1, 2)]);
    assert_eq!(
        a.fleet.engine().shipped_through.load(Ordering::Acquire),
        2,
        "the engine may drop its log through the record"
    );
    a.fleet.close_all().await;
}

#[tokio::test]
async fn a_ship_with_no_write_ships_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    a.fleet.ship_now(&key).await.unwrap();
    let before = objects(&a, &key);
    let again = a.fleet.ship_now(&key).await.unwrap();
    assert_eq!(again.shipped, 0);
    assert_eq!(again.generation, None);
    assert_eq!(objects(&a, &key), before, "no object is written");
    a.fleet.close_all().await;
}

#[tokio::test]
async fn a_new_volume_restores_the_base_and_replays_its_records() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    for value in ["plan", "ship", "run"] {
        write(&a, &key, value).await;
        a.fleet.ship_now(&key).await.unwrap();
    }
    let id = newest(&a, &key);
    assert_eq!(spans(&records(&a, &key, &id)), [(1, 2), (2, 3)]);
    a.fleet.close_all().await;

    let b = host(tmp.path(), "vol-b", true);
    assert_eq!(read(&b, &key).await, ["plan", "ship", "run"]);
    assert_eq!(b.fleet.engine().replayed.load(Ordering::Relaxed), 2);
    b.fleet.close_all().await;
}

#[tokio::test]
async fn close_ships_the_last_record() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    a.fleet.ship_now(&key).await.unwrap();
    write(&a, &key, "unshipped").await;
    a.fleet.close(&key).await;
    let id = newest(&a, &key);
    assert_eq!(complete(&a, &key).len(), 1, "the close ships no base");
    assert_eq!(spans(&records(&a, &key, &id)), [(1, 2)]);
    a.fleet.close_all().await;

    let b = host(tmp.path(), "vol-b", true);
    assert_eq!(read(&b, &key).await, ["plan", "unshipped"]);
    b.fleet.close_all().await;
}

#[tokio::test]
async fn a_close_before_the_first_ship_ships_a_base() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    assert!(complete(&a, &key).is_empty());
    a.fleet.close(&key).await;
    let id = newest(&a, &key);
    assert_eq!(manifest(&a, &key, &id).log, Some(LogPosition::new(1)));
    a.fleet.close_all().await;
}

#[tokio::test]
async fn a_gap_in_the_log_ships_a_new_base() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    let first = a.fleet.ship_now(&key).await.unwrap().generation.unwrap();
    a.fleet.engine().log_gap.store(true, Ordering::Release);
    write(&a, &key, "ship").await;
    let second = a.fleet.ship_now(&key).await.unwrap();
    let second = second.generation.expect("a gap ships a new base");
    assert_ne!(first, second);
    assert_eq!(manifest(&a, &key, &second).log, Some(LogPosition::new(2)));
    a.fleet.engine().log_gap.store(false, Ordering::Release);
    write(&a, &key, "run").await;
    let record = a.fleet.ship_now(&key).await.unwrap();
    assert_eq!(record.generation, None);
    assert_eq!(spans(&records(&a, &key, &second)), [(2, 3)]);
    a.fleet.close_all().await;

    let b = host(tmp.path(), "vol-b", true);
    assert_eq!(read(&b, &key).await, ["plan", "ship", "run"]);
    b.fleet.close_all().await;
}

#[tokio::test]
async fn a_reopen_starts_a_new_base_and_reuses_the_unchanged_files() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    let first = a.fleet.ship_now(&key).await.unwrap().generation.unwrap();
    a.fleet.close(&key).await;
    let db = a.fleet.open(&key).await.unwrap();
    let again = a.fleet.ship_now(&key).await.unwrap();
    let second = again.generation.expect("each open ships its own base");
    assert_ne!(first, second);
    assert_eq!(again.shipped, 0, "the file is held by the first base");
    assert_eq!(again.reused, 1);
    drop(db);
    a.fleet.close_all().await;
}

#[tokio::test]
async fn a_restore_to_a_point_replays_only_the_records_shipped_before_it() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    a.fleet.ship_now(&key).await.unwrap();
    write(&a, &key, "ship").await;
    a.fleet.ship_now(&key).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let target = a.replication.now();
    tokio::time::sleep(Duration::from_millis(20)).await;
    write(&a, &key, "late").await;
    a.fleet.ship_now(&key).await.unwrap();
    a.fleet.close(&key).await;

    a.fleet.restore_to_point(&key, Some(target)).await.unwrap();
    assert_eq!(read(&a, &key).await, ["plan", "ship"]);
    // The restored database ships its own base at the close: it is the
    // newest state now, as after a restore in `generations` mode.
    a.fleet.close(&key).await;
    a.fleet.restore_latest(&key).await.unwrap();
    assert_eq!(read(&a, &key).await, ["plan", "ship"]);
    a.fleet.close_all().await;
}

#[tokio::test]
async fn a_prune_removes_the_records_of_old_bases() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    let mut bases = Vec::new();
    for (index, value) in ["one", "two", "three"].into_iter().enumerate() {
        // A gap forces a base for each value after the first.
        a.fleet.engine().log_gap.store(index > 0, Ordering::Release);
        write(&a, &key, value).await;
        bases.push(a.fleet.ship_now(&key).await.unwrap().generation.unwrap());
        a.fleet.engine().log_gap.store(false, Ordering::Release);
        write(&a, &key, &format!("{value}-record")).await;
        a.fleet.ship_now(&key).await.unwrap();
    }
    assert_eq!(complete(&a, &key), bases[1..]);
    assert!(
        records(&a, &key, &bases[0]).is_empty(),
        "the records of a pruned base are gone"
    );
    assert_eq!(records(&a, &key, &bases[2]).len(), 1);
    a.fleet.close_all().await;

    let b = host(tmp.path(), "vol-b", true);
    assert_eq!(
        read(&b, &key).await,
        [
            "one",
            "one-record",
            "two",
            "two-record",
            "three",
            "three-record"
        ]
    );
    b.fleet.close_all().await;
}

#[tokio::test]
async fn the_restore_check_finds_a_damaged_record() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    a.fleet.ship_now(&key).await.unwrap();
    write(&a, &key, "ship").await;
    a.fleet.ship_now(&key).await.unwrap();
    let report = a.fleet.check_replica_sample(1).await.unwrap();
    assert_eq!(report.passed, [key.name()]);
    let record = objects(&a, &key)
        .into_iter()
        .find(|object| object.contains("/log/"))
        .unwrap();
    a.replication
        .destination()
        .put(&record, b"damaged")
        .unwrap();
    let report = a.fleet.check_replica_sample(1).await.unwrap();
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert!(report.failed[0].1.contains("hash"), "{report:?}");
    a.fleet.close_all().await;
}

#[tokio::test]
async fn a_damaged_record_refuses_the_restore_and_keeps_the_database() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    a.fleet.ship_now(&key).await.unwrap();
    write(&a, &key, "ship").await;
    a.fleet.close(&key).await;
    let record = objects(&a, &key)
        .into_iter()
        .find(|object| object.contains("/log/"))
        .unwrap();
    a.replication
        .destination()
        .put(&record, b"damaged")
        .unwrap();
    let refused = a.fleet.restore_latest(&key).await;
    assert!(
        matches!(refused, Err(super::FleetError::Restore { .. })),
        "{refused:?}"
    );
    assert_eq!(read(&a, &key).await, ["plan", "ship"], "the database stays");
    a.fleet.close_all().await;
}

#[tokio::test]
async fn a_host_that_gets_its_range_back_replays_the_newer_owners_records() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryOwnership::new(Arc::new(crate::time::SystemClock)));
    let a = host(tmp.path(), "vol-a", true);
    let own_a = own(&a, &store, "a").await;
    let key = acme(&a.fleet);
    write(&a, &key, "a1").await;
    a.fleet.ship_now(&key).await.unwrap();
    write(&a, &key, "a2").await;
    // A close, not `close_all`: A serves again later.
    a.fleet.close(&key).await;
    assert!(a.fleet.release_ownership().await);

    let b = host(tmp.path(), "vol-b", true);
    own(&b, &store, "b").await;
    write(&b, &key, "b1").await;
    let base = b.fleet.ship_now(&key).await.unwrap().generation.unwrap();
    write(&b, &key, "b2").await;
    b.fleet.close_all().await;
    assert_eq!(spans(&records(&b, &key, &base)), [(3, 4)]);
    assert!(b.fleet.release_ownership().await);

    // A claims again. Its file holds only `a1` and `a2`: the replica is
    // newer, and its last write is in a record.
    assert_eq!(own_a.refresh().await.claimed.len(), 1);
    assert_eq!(read(&a, &key).await, ["a1", "a2", "b1", "b2"]);
    a.fleet.close_all().await;
}

#[tokio::test]
async fn stats_and_health_report_the_log_mode_and_its_rpo() {
    let tmp = tempfile::tempdir().unwrap();
    let a = host(tmp.path(), "vol-a", false);
    let stats = a.fleet.stats();
    assert_eq!(stats.ship_mode, "log");
    assert_eq!(stats.rpo_secs, Some(HOUR.as_secs()));
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    a.fleet.ship_now(&key).await.unwrap();
    write(&a, &key, "ship").await;
    a.fleet.ship_now(&key).await.unwrap();
    assert!(
        a.fleet.replicated_through(&key).is_some(),
        "a record moves the replica bound"
    );
    let health = a.replication.indicator().check().await;
    assert_eq!(health.status, crate::actuator::HealthStatus::Up);
    assert_eq!(health.details["ship_mode"], "log");
    assert_eq!(health.details["rpo_seconds"], HOUR.as_secs());
    a.fleet.close_all().await;
}

/// A clock the test sets, also back.
#[derive(Debug)]
struct SetClock(std::sync::Mutex<crate::time::Timestamp>);

impl SetClock {
    fn at(ms: i64) -> Arc<Self> {
        Arc::new(Self(std::sync::Mutex::new(
            crate::time::Timestamp::from_millisecond(ms).unwrap(),
        )))
    }

    fn set(&self, ms: i64) {
        *self.0.lock().unwrap() = crate::time::Timestamp::from_millisecond(ms).unwrap();
    }
}

impl crate::time::ClockSource for SetClock {
    fn now(&self) -> crate::time::Timestamp {
        *self.0.lock().unwrap()
    }
}

#[tokio::test]
async fn a_clock_step_back_keeps_the_records_and_bases_in_ship_order() {
    const T: i64 = 1_800_000_000_000;
    let tmp = tempfile::tempdir().unwrap();
    let clock = SetClock::at(T + 100);
    let destination: Arc<dyn crate::replication::ReplicaDestination> =
        Arc::new(crate::replication::FileDestination::new(tmp.path().join("replicas")).unwrap());
    let replication = replication_on(
        tmp.path(),
        "control.db",
        false,
        Duration::ZERO,
        destination,
        Arc::clone(&clock) as _,
    );
    let a = install(
        tmp.path(),
        "vol-a",
        log_engine(),
        false,
        Duration::ZERO,
        replication,
    );
    let key = acme(&a.fleet);
    write(&a, &key, "plan").await;
    let base = a.fleet.ship_now(&key).await.unwrap().generation.unwrap();
    clock.set(T + 200);
    write(&a, &key, "ship").await;
    a.fleet.ship_now(&key).await.unwrap();
    // The clock steps back below the first record.
    clock.set(T + 150);
    write(&a, &key, "run").await;
    a.fleet.ship_now(&key).await.unwrap();
    let shipped = records(&a, &key, &base);
    let times: Vec<i64> = shipped.iter().map(|record| record.created_ms - T).collect();
    assert_eq!(
        times,
        [200, 200],
        "a later record is not dated before an earlier one"
    );
    // A restore to the time of the first record takes both: the second is
    // dated with it.
    let chain = generations::log_chain(&shipped, LogPosition::new(1), T + 200);
    assert_eq!(spans(&chain), [(1, 2), (2, 3)]);

    // A gap forces a base while the clock is still behind: it is dated at
    // or after the records it holds.
    a.fleet.engine().log_gap.store(true, Ordering::Release);
    write(&a, &key, "after").await;
    let next = a.fleet.ship_now(&key).await.unwrap().generation.unwrap();
    let created = segment_ms(&next);
    assert!(
        created >= T + 200,
        "the base at {} is before a record it holds",
        created - T
    );
    a.fleet.close_all().await;
}

/// The creation time of generation `id`.
fn segment_ms(id: &str) -> i64 {
    crate::replication::segment::parse_generation_id(id)
        .unwrap()
        .created_ms
}
