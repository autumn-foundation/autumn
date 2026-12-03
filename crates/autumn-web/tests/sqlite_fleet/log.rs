//! A plugin engine in `ShipMode::Log` replicates continuously, with only
//! the public API. A new volume serves every write: the base from its
//! files, the rest from the log records the engine replays.
//!
//! One database is a directory with two files: `identity` (key and epoch)
//! and `journal` (one value per line, only ever appended). The log position
//! is the number of journal lines.

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use autumn_web::config::DatabaseFleetConfig;
use autumn_web::db::fleet::{
    DatabaseFleet, FleetEngine, FleetError, LogBase, LogPosition, LogRead, LogRecord, ShipMode,
};
use autumn_web::db::fleet_replication::FleetReplication;
use autumn_web::db::fleet_tombstones::FleetTombstones;
use autumn_web::fleet_layout::{FleetDbKey, FleetMode};
use autumn_web::lock::FencingToken;
use autumn_web::plugin_conformance::CheckStatus;
use autumn_web::plugin_conformance::fleet::{FleetFixture, run_fleet_conformance};
use autumn_web::replication::{FileDestination, ReplicaDestination, ReplicationSettings};
use autumn_web::time::{ClockSource, SystemClock};

use super::control_pool;

/// A journal engine. It counts what core asks of its log.
#[derive(Debug, Default)]
struct JournalEngine {
    shipped_through: AtomicU64,
    replayed: AtomicU64,
}

#[derive(Debug, Clone)]
struct JournalHandle(PathBuf);

fn io(op: &'static str) -> impl FnOnce(std::io::Error) -> FleetError {
    move |e| FleetError::Io {
        op,
        detail: e.to_string(),
    }
}

fn identity(path: &FsPath) -> Result<(String, u64), FleetError> {
    let text = std::fs::read_to_string(path.join("identity")).map_err(io("read identity"))?;
    let mut lines = text.lines();
    let name = lines.next().unwrap_or_default().to_owned();
    Ok((name, lines.next().unwrap_or("0").parse().unwrap_or(0)))
}

fn journal(path: &FsPath) -> Result<Vec<String>, FleetError> {
    Ok(std::fs::read_to_string(path.join("journal"))
        .map_err(io("read journal"))?
        .lines()
        .map(str::to_owned)
        .collect())
}

fn position(lines: usize) -> LogPosition {
    LogPosition::new(u64::try_from(lines).unwrap())
}

impl FleetEngine for JournalEngine {
    type Handle = JournalHandle;

    async fn open(
        &self,
        key: &FleetDbKey,
        path: &FsPath,
        epoch: Option<FencingToken>,
    ) -> Result<JournalHandle, FleetError> {
        let name = key.name();
        let epoch = epoch.map_or(0, FencingToken::get);
        if path.is_dir() {
            let (found, stamp) = identity(path)?;
            if found != name {
                return Err(FleetError::Misplaced { name, found });
            }
            if epoch > 0 && stamp > epoch {
                return Err(FleetError::NewerEpoch {
                    name,
                    epoch,
                    found: stamp,
                });
            }
            if epoch > stamp {
                std::fs::write(path.join("identity"), format!("{name}\n{epoch}\n"))
                    .map_err(io("stamp"))?;
            }
        } else {
            std::fs::create_dir_all(path).map_err(io("create"))?;
            std::fs::write(path.join("identity"), format!("{name}\n{epoch}\n"))
                .map_err(io("create"))?;
            std::fs::write(path.join("journal"), "").map_err(io("create"))?;
        }
        Ok(JournalHandle(path.to_path_buf()))
    }

    fn close(&self, _: &JournalHandle) {}

    fn in_use(&self, _: &JournalHandle) -> bool {
        false
    }

    async fn snapshot(
        &self,
        handle: &JournalHandle,
        path: &FsPath,
        dir: &FsPath,
    ) -> Result<Vec<PathBuf>, FleetError> {
        Ok(self.log_base(handle, path, dir).await?.files)
    }

    fn remove(&self, _: &FleetDbKey, path: &FsPath) -> Result<bool, FleetError> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io("remove")(e)),
        }
    }

    fn resident_bytes(&self, _: &JournalHandle) -> u64 {
        1
    }

    fn ship_mode(&self) -> ShipMode {
        ShipMode::Log {
            every: Duration::from_hours(1),
            base_every: Duration::from_hours(2),
        }
    }

    fn exists(&self, path: &FsPath) -> bool {
        path.is_dir()
    }

    fn epoch_stamp(&self, _: &FleetDbKey, path: &FsPath) -> Result<Option<u64>, FleetError> {
        identity(path).map(|(_, epoch)| Some(epoch))
    }

    async fn log_base(
        &self,
        _: &JournalHandle,
        path: &FsPath,
        dir: &FsPath,
    ) -> Result<LogBase, FleetError> {
        let copy = dir.join(path.file_name().ok_or_else(|| FleetError::Io {
            op: "snapshot",
            detail: "no file name".to_owned(),
        })?);
        std::fs::create_dir_all(&copy).map_err(io("snapshot"))?;
        // One read of the journal: the copy and the position agree.
        let lines = journal(path)?;
        let mut body = lines.join("\n");
        if !lines.is_empty() {
            body.push('\n');
        }
        std::fs::copy(path.join("identity"), copy.join("identity")).map_err(io("snapshot"))?;
        std::fs::write(copy.join("journal"), body).map_err(io("snapshot"))?;
        Ok(LogBase::new(
            vec![copy.join("identity"), copy.join("journal")],
            position(lines.len()),
        ))
    }

    async fn read_log(
        &self,
        _: &JournalHandle,
        path: &FsPath,
        from: LogPosition,
        out: &FsPath,
    ) -> Result<LogRead, FleetError> {
        let lines = journal(path)?;
        let start = usize::try_from(from.get()).unwrap();
        if start > lines.len() {
            return Ok(LogRead::Gap);
        }
        if start == lines.len() {
            return Ok(LogRead::Empty);
        }
        let mut body = lines[start..].join("\n");
        body.push('\n');
        std::fs::write(out, body).map_err(io("read log"))?;
        Ok(LogRead::Written {
            through: position(lines.len()),
        })
    }

    fn log_shipped(&self, _: &JournalHandle, through: LogPosition) {
        self.shipped_through.store(through.get(), Ordering::Release);
    }

    fn replay_log(
        &self,
        key: &FleetDbKey,
        path: &FsPath,
        records: &[LogRecord],
    ) -> Result<(), FleetError> {
        use std::io::Write as _;

        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .open(path.join("journal"))
            .map_err(io("replay"))?;
        let mut have = journal(path)?.len();
        for record in records {
            if position(have) != record.from {
                return Err(FleetError::Restore {
                    name: key.name(),
                    detail: format!("a record at {} on {have} line(s)", record.from),
                });
            }
            let body = std::fs::read_to_string(&record.file).map_err(io("replay"))?;
            out.write_all(body.as_bytes()).map_err(io("replay"))?;
            have += body.lines().count();
            self.replayed.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn append(handle: &JournalHandle, value: &str) -> Result<(), String> {
    use std::io::Write as _;

    let mut out = std::fs::OpenOptions::new()
        .append(true)
        .open(handle.0.join("journal"))
        .map_err(|e| e.to_string())?;
    writeln!(out, "{value}").map_err(|e| e.to_string())
}

fn config(root: &FsPath, restore_missing: bool) -> DatabaseFleetConfig {
    DatabaseFleetConfig {
        mode: FleetMode::Tenant,
        root: root.display().to_string(),
        path: None,
        max_open: 4,
        max_resident_bytes: 0,
        min_residency: Duration::ZERO,
        max_open_policy: autumn_web::config::FleetMaxOpenPolicy::Soft,
        pool_size: 1,
        create_on_demand: Some(true),
        idle_close_secs: 0,
        restore_missing,
        ownership: None,
        replica_retention_after_delete: Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 1,
        replica_key: None,
        mmap_size: 0,
        cache_size_kib: 0,
    }
}

/// A fleet of `config` with a replica in `dir/replicas` and tombstones on
/// the shared control database.
fn replicated(dir: &FsPath, config: &DatabaseFleetConfig) -> DatabaseFleet<JournalEngine> {
    let fleet = DatabaseFleet::with_engine(config, JournalEngine::default()).unwrap();
    let clock: Arc<dyn ClockSource> = Arc::new(SystemClock);
    let destination: Arc<dyn ReplicaDestination> =
        Arc::new(FileDestination::new(dir.join("replicas")).unwrap());
    let replication = FleetReplication::new(
        destination,
        ReplicationSettings {
            database_path: PathBuf::new(),
            root: "app/log".to_owned(),
            sync_interval: Duration::from_secs(1),
            snapshot_interval: Duration::from_hours(1),
            max_wal_bytes: 4 * 1024 * 1024,
            retention: Duration::from_hours(1),
            verify_interval: None,
        },
        Duration::from_secs(30),
        config.restore_missing,
        Arc::clone(&clock),
    )
    .with_tombstones(Arc::new(FleetTombstones::new(control_pool(dir), clock)));
    assert!(fleet.install_replication(Arc::new(replication)).is_ok());
    fleet
}

#[tokio::test]
async fn a_new_volume_serves_the_base_and_the_replayed_log() {
    let tmp = tempfile::tempdir().unwrap();
    let a = replicated(tmp.path(), &config(&tmp.path().join("vol-a"), false));
    let key = a.key_for("acme").unwrap();
    let db = a.open(&key).await.unwrap();
    append(db.handle(), "plan").unwrap();
    let base = a.ship_now(&key).await.unwrap();
    assert!(base.generation.is_some(), "the first ship is a base");
    append(db.handle(), "ship").unwrap();
    let record = a.ship_now(&key).await.unwrap();
    assert_eq!((record.generation, record.shipped), (None, 1));
    assert_eq!(record.bytes, 5, "a record holds only the new line");
    append(db.handle(), "after the last tick").unwrap();
    drop(db);
    a.close_all().await;
    assert_eq!(a.engine().shipped_through.load(Ordering::Acquire), 3);

    let b = replicated(tmp.path(), &config(&tmp.path().join("vol-b"), true));
    let db = b.open(&key).await.unwrap();
    assert_eq!(
        journal(&db.handle().0).unwrap(),
        ["plan", "ship", "after the last tick"]
    );
    assert_eq!(b.engine().replayed.load(Ordering::Relaxed), 2);
    drop(db);
    b.close_all().await;
}

/// The conformance fixture of the journal engine.
struct Journal;

impl FleetFixture for Journal {
    type Engine = JournalEngine;

    async fn fleet(
        &self,
        config: DatabaseFleetConfig,
    ) -> Result<DatabaseFleet<JournalEngine>, String> {
        let scratch = FsPath::new(&config.root)
            .parent()
            .ok_or("the root has no parent")?
            .to_path_buf();
        Ok(replicated(&scratch, &config))
    }

    async fn write(&self, handle: &JournalHandle, value: &str) -> Result<(), String> {
        append(handle, value)
    }

    async fn read(&self, handle: &JournalHandle) -> Result<Vec<String>, String> {
        journal(&handle.0).map_err(|e| e.to_string())
    }

    async fn restore(
        &self,
        fleet: &DatabaseFleet<JournalEngine>,
        key: &FleetDbKey,
    ) -> Option<Result<(), FleetError>> {
        Some(fleet.restore_latest(key).await)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_engine_of_a_plugin_passes_the_conformance_kit() {
    let tmp = tempfile::tempdir().unwrap();
    let report = run_fleet_conformance("journal", &Journal, tmp.path()).await;
    assert!(report.passed(), "{}", report.to_text_report());
    for check in &report.checks {
        let expected = match check.name.as_str() {
            // `Generations` only.
            "fleet-unchanged-files" => CheckStatus::Skip,
            _ => CheckStatus::Pass,
        };
        assert_eq!(check.status, expected, "{}: {}", check.name, check.message);
    }
}
