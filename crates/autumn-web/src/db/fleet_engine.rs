//! The engine seam of a fleet (ADR 0040 §1).
//!
//! A [`DatabaseFleet`](super::fleet::DatabaseFleet) does the work that does
//! not depend on the database engine: keys and paths, the path lock,
//! single-flight opens, eviction, the memory budget, leases, ownership and
//! fencing. A [`FleetEngine`] does the rest: it opens, closes, copies and
//! removes one database.
//!
//! `SqliteEngine` (with the `sqlite` feature) is the first engine. An engine
//! for another database goes in that database's plugin, not in core. Test it
//! with [`plugin_conformance::fleet`](crate::plugin_conformance::fleet).
//!
//! # Contract
//!
//! - `open` makes a new database when none is at the path, and stamps the
//!   key and the epoch in it. It refuses a database that records another key
//!   ([`FleetError::Misplaced`]) or a newer epoch ([`FleetError::NewerEpoch`]).
//!   It never lowers the stamp.
//! - Core calls `open` only once at a time for one key in one process. Two
//!   processes can open one path at once: make the create atomic.
//! - `close` runs once, after core stops new use. Core then waits until
//!   `in_use` is `false`.
//! - `snapshot` writes `dir/<file name of path>`: one file, or one directory
//!   with its files. To restore a copy, core puts that entry at a database
//!   path.
//! - `remove` deletes the database at the path and its sidecars. Core holds
//!   the path lock and has closed the database in this process.
//! - In [`ShipMode::Generations`], the snapshot of a database with no change
//!   must be the same bytes. Core then ships nothing.
//! - In [`ShipMode::Log`], `log_base` and `read_log` give the changes of the
//!   database in order, and `replay_log` applies them to a base copy. Only
//!   one process may write a database while one has it open: refuse a
//!   second open of the path in another process (the engine's own lock).
//!
//! # Shipping
//!
//! Core owns every write to the replica of a database: the generations, the
//! `epoch-<n>` markers, the tombstone marker and the restores. An engine
//! gives files to core (`snapshot`) and never writes the replica itself.
//! Core checks the fence before each `put`, in every mode. See
//! [`FencedDestination`](crate::replication::FencedDestination).

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::fleet::FleetError;
use crate::fleet_layout::FleetDbKey;
use crate::lock::FencingToken;

/// How the databases of an engine get to object storage.
#[derive(Clone)]
#[non_exhaustive]
pub enum ShipMode {
    /// The engine streams its changes. Core drives the shipper and fences
    /// each `put`. Core has one continuous shipper: `SQLite` WAL shipping.
    Continuous(Arc<dyn ContinuousShipper>),
    /// Core calls [`FleetEngine::snapshot`] every `every` while the
    /// database is open, and once at close. It ships only the files whose
    /// content hash is not in the previous generation. The RPO is `every`.
    ///
    /// The first call is at a random time in the first `every` after the
    /// open. This spreads the ships of databases that open at the same time.
    ///
    /// Core ships each changed file whole, not a diff. Bytes written to the
    /// replica a day ≈ `changed files × file size × 86,400 / every`, with
    /// `every` in seconds. The write volume sets the RPO. Calculate `every`
    /// from the write volume, not from the default. Prune keeps the two
    /// newest generations and the files that they name. Thus storage stays
    /// bounded. See "What a generation costs" in `docs/guide/sqlite-fleet.md`.
    Generations {
        /// How often core ships a generation. Zero means one second.
        every: Duration,
    },
    /// No replica. A restore calls [`FleetEngine::rebuild`]. No RPO: the
    /// data is derived from a source.
    Rebuild,
    /// Continuous replication for a plugin engine: a base copy, then the
    /// engine's change log.
    ///
    /// Core ships a base generation ([`FleetEngine::log_base`]) at the
    /// first tick after an open, and a new one every `base_every`. Between
    /// two bases, core reads the log every `every`
    /// ([`FleetEngine::read_log`]) and ships what is new as one record
    /// under the base. A restore takes the base and the records that follow
    /// it without a gap, and the engine applies them
    /// ([`FleetEngine::replay_log`]). The RPO is `every`.
    ///
    /// A record holds only the changes since the last one, so a ship costs
    /// the bytes written, not the size of the database. `base_every` bounds
    /// how many records a restore replays, and how long the replica keeps
    /// them: a prune keeps the two newest bases with their records.
    ///
    /// When the engine no longer has the log after the last record
    /// ([`LogRead::Gap`]), core ships a new base at once.
    Log {
        /// How often core ships the log. Zero means one second.
        every: Duration,
        /// How often core ships a new base. At least `every`.
        base_every: Duration,
    },
}

impl ShipMode {
    /// The name for health and stats: `continuous`, `generations`,
    /// `rebuild` or `log`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Continuous(_) => "continuous",
            Self::Generations { .. } => "generations",
            Self::Rebuild => "rebuild",
            Self::Log { .. } => "log",
        }
    }

    /// The ship interval of `Generations` and `Log`, at least one second.
    /// `None` in the other modes.
    #[must_use]
    pub const fn every(&self) -> Option<Duration> {
        match self {
            Self::Generations { every } | Self::Log { every, .. } => {
                Some(at_least_a_second(*every))
            }
            _ => None,
        }
    }

    /// The base interval of `Log`, at least [`every`](Self::every). `None`
    /// in the other modes.
    #[must_use]
    pub const fn base_every(&self) -> Option<Duration> {
        match self {
            Self::Log { every, base_every } => {
                let every = at_least_a_second(*every);
                if base_every.as_nanos() < every.as_nanos() {
                    Some(every)
                } else {
                    Some(*base_every)
                }
            }
            _ => None,
        }
    }

    /// Whether core ships generations of files in this mode: `Generations`
    /// and `Log`.
    #[must_use]
    pub const fn ships_generations(&self) -> bool {
        matches!(self, Self::Generations { .. } | Self::Log { .. })
    }
}

/// `every`, or one second when it is zero.
const fn at_least_a_second(every: Duration) -> Duration {
    if every.is_zero() {
        Duration::from_secs(1)
    } else {
        every
    }
}

impl fmt::Debug for ShipMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Continuous(shipper) => {
                f.debug_tuple("Continuous").field(&shipper.name()).finish()
            }
            Self::Generations { every } => {
                f.debug_struct("Generations").field("every", every).finish()
            }
            Self::Rebuild => f.write_str("Rebuild"),
            Self::Log { every, base_every } => f
                .debug_struct("Log")
                .field("every", every)
                .field("base_every", base_every)
                .finish(),
        }
    }
}

/// A place in the change log of one database. The engine picks the unit:
/// a byte offset, or a sequence number. Within one base, a later change
/// has a greater position.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct LogPosition(u64);

impl LogPosition {
    /// The position `value`.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The number of the position.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for LogPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A base copy of a database, from [`FleetEngine::log_base`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LogBase {
    /// Every file of the copy, as [`FleetEngine::snapshot`] returns them.
    pub files: Vec<PathBuf>,
    /// The copy holds every change through this position, and none after.
    pub position: LogPosition,
}

impl LogBase {
    /// A copy of `files` that holds every change through `position`.
    #[must_use]
    pub const fn new(files: Vec<PathBuf>, position: LogPosition) -> Self {
        Self { files, position }
    }
}

/// What [`FleetEngine::read_log`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LogRead {
    /// No change after the position. The engine wrote no file.
    Empty,
    /// The engine wrote the changes after the position into the file, up
    /// to and including `through`. `through` is greater than the position.
    Written {
        /// The position of the last change in the file.
        through: LogPosition,
    },
    /// The engine no longer has the log after the position: it dropped or
    /// rewrote it. Core ships a new base.
    Gap,
}

/// One shipped part of the log, given to [`FleetEngine::replay_log`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LogRecord {
    /// The record holds the changes after this position.
    pub from: LogPosition,
    /// The position of the last change in the record.
    pub through: LogPosition,
    /// The bytes that [`FleetEngine::read_log`] wrote, checked against
    /// their hash.
    pub file: PathBuf,
}

impl LogRecord {
    /// The record of the changes after `from` through `through`, in `file`.
    #[must_use]
    pub const fn new(from: LogPosition, through: LogPosition, file: PathBuf) -> Self {
        Self {
            from,
            through,
            file,
        }
    }
}

mod sealed {
    /// Only core implements [`ContinuousShipper`](super::ContinuousShipper).
    pub trait Sealed {}
}

/// A shipper that streams the changes of a database.
///
/// Core drives it and fences each `put`. The trait is sealed: core has one,
/// `SQLite` WAL shipping. An engine plugin streams its changes with
/// [`ShipMode::Log`].
pub trait ContinuousShipper: sealed::Sealed + Send + Sync + 'static {
    /// The name of the shipper, for health and logs.
    fn name(&self) -> &'static str;
}

/// `SQLite` WAL shipping: the continuous shipper of `SqliteEngine`.
#[cfg(feature = "sqlite")]
#[derive(Debug)]
pub(crate) struct WalShipper;

#[cfg(feature = "sqlite")]
impl sealed::Sealed for WalShipper {}

#[cfg(feature = "sqlite")]
impl ContinuousShipper for WalShipper {
    fn name(&self) -> &'static str {
        "sqlite-wal"
    }
}

/// One database engine of a fleet. See the module docs for the contract.
pub trait FleetEngine: Send + Sync + 'static {
    /// What a handler uses: a connection pool, or a database handle.
    type Handle: Clone + Send + Sync + 'static;

    /// Opens the database of `key` at `path`, or makes it when none is
    /// there. Stamps `epoch` on it. A new database has the stamp before it
    /// returns. With `epoch` `None` (no ownership), stamp and check no
    /// epoch. Make the check and the stamp one atomic step: two processes
    /// can open one path at once.
    ///
    /// # Errors
    ///
    /// [`FleetError::Misplaced`] when the database records another key.
    /// [`FleetError::NewerEpoch`] when it records an epoch above `epoch`.
    /// Another [`FleetError`] when the open fails.
    fn open(
        &self,
        key: &FleetDbKey,
        path: &Path,
        epoch: Option<FencingToken>,
    ) -> impl Future<Output = Result<Self::Handle, FleetError>> + Send;

    /// Closes `handle`. New use fails after this. Runs on a blocking thread.
    fn close(&self, handle: &Self::Handle);

    /// Whether a user still holds part of `handle` (a checked-out
    /// connection, or a waiter). Core does not evict a database in use.
    /// Core calls this with its state lock held: keep it fast, do not
    /// block, and do not call the fleet.
    fn in_use(&self, handle: &Self::Handle) -> bool;

    /// Writes a consistent copy of the database at `path` into `dir`, as
    /// `dir/<file name of path>`. Returns every file it wrote.
    ///
    /// In [`ShipMode::Generations`], core also calls it with a closed
    /// `handle`: for the last generation of a close, and later to ship a
    /// close that did not ship. Every use in this process has ended, and
    /// opens wait for the copy: copy the files at `path`. Another process
    /// on the volume can still have the database open.
    ///
    /// # Errors
    ///
    /// A [`FleetError`] when the copy fails.
    fn snapshot(
        &self,
        handle: &Self::Handle,
        path: &Path,
        dir: &Path,
    ) -> impl Future<Output = Result<Vec<PathBuf>, FleetError>> + Send;

    /// Deletes the database at `path` and its sidecars. Returns `false`
    /// when no database was there. Runs on a blocking thread.
    ///
    /// # Errors
    ///
    /// [`FleetError::InUseElsewhere`] when another process has it open. An
    /// I/O [`FleetError`] when a file cannot be removed.
    fn remove(&self, key: &FleetDbKey, path: &Path) -> Result<bool, FleetError>;

    /// The memory the open database holds, in bytes. Eviction counts it
    /// against `max_resident_bytes`. Core calls this with its state lock
    /// held: keep it fast, do not block, and do not call the fleet.
    fn resident_bytes(&self, handle: &Self::Handle) -> u64;

    /// How the databases get to object storage.
    fn ship_mode(&self) -> ShipMode;

    /// Whether a database is at `path`. Default: anything is there. The
    /// `SQLite` engine wants a file: a directory at the path is no database.
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    /// Files beside `path` that belong to its database (a `-wal`). Core
    /// removes them when it finds them with no database. Default: none.
    fn sidecars(&self, path: &Path) -> Vec<PathBuf> {
        let _ = path;
        Vec::new()
    }

    /// Schema migrations the engine applied since boot. Default: `0`.
    fn migrations_applied(&self) -> u64 {
        0
    }

    /// The epoch stamp of the database at `path`. Runs on a blocking
    /// thread. Default: `None`, unknown.
    ///
    /// Core reads it before an open under ownership. When the replica holds
    /// a newer epoch of another owner, core restores the database from the
    /// replica first. With `None`, in [`ShipMode::Generations`], core
    /// counts the stamp as 0: it restores at each new epoch that another
    /// owner wrote. In the other modes it keeps the database on disk.
    ///
    /// # Errors
    ///
    /// A [`FleetError`] when the stamp cannot be read.
    fn epoch_stamp(&self, key: &FleetDbKey, path: &Path) -> Result<Option<u64>, FleetError> {
        let _ = (key, path);
        Ok(None)
    }

    /// Builds the database of `key` at `path` again from its source. For
    /// [`ShipMode::Rebuild`]: core calls it for a restore of a database that
    /// is on disk. A deleted database is not rebuilt. Core has closed the
    /// database and keeps new opens out. Stamp the key, as `open` does.
    /// Default: [`FleetError::NotReplicated`].
    ///
    /// # Errors
    ///
    /// A [`FleetError`] when the rebuild fails.
    fn rebuild(
        &self,
        key: &FleetDbKey,
        path: &Path,
    ) -> impl Future<Output = Result<(), FleetError>> + Send {
        let _ = path;
        let name = key.name();
        async move { Err(FleetError::NotReplicated { name }) }
    }

    /// For [`ShipMode::Log`]: write a consistent copy of the database at
    /// `path` into `dir`, as [`snapshot`](Self::snapshot) does, and give the
    /// position of the last change the copy holds. `read_log` from that
    /// position then gives every change after the copy.
    ///
    /// Core calls it with an open `handle`, and as `snapshot` with a closed
    /// one: then copy the files at `path`.
    ///
    /// Default: [`FleetError::NotReplicated`].
    ///
    /// # Errors
    ///
    /// A [`FleetError`] when the copy fails.
    fn log_base(
        &self,
        handle: &Self::Handle,
        path: &Path,
        dir: &Path,
    ) -> impl Future<Output = Result<LogBase, FleetError>> + Send {
        let _ = (handle, dir);
        let name = path.display().to_string();
        async move { Err(FleetError::NotReplicated { name }) }
    }

    /// For [`ShipMode::Log`]: write every committed change after `from`
    /// into the one file `out`, and end at a commit. A replica never holds
    /// half a transaction.
    ///
    /// Return [`LogRead::Written`] with the position of the last change,
    /// [`LogRead::Empty`] when nothing is after `from` (write no file), or
    /// [`LogRead::Gap`] when the log after `from` is gone. Core calls it
    /// one at a time for one database, with a `from` that a base or an
    /// earlier read gave.
    ///
    /// Core also calls it with a closed `handle`, for the last record of a
    /// close: every use in this process has ended, so read the log files
    /// at `path`.
    ///
    /// Default: [`FleetError::NotReplicated`].
    ///
    /// # Errors
    ///
    /// A [`FleetError`] when the read fails. Core tries again at the next
    /// tick from the same `from`.
    fn read_log(
        &self,
        handle: &Self::Handle,
        path: &Path,
        from: LogPosition,
        out: &Path,
    ) -> impl Future<Output = Result<LogRead, FleetError>> + Send {
        let _ = (handle, from, out);
        let name = path.display().to_string();
        async move { Err(FleetError::NotReplicated { name }) }
    }

    /// For [`ShipMode::Log`]: every change through `through` is in the
    /// replica. The engine may now drop its log up to there. Keep the log
    /// after it until a later call: a drop of it costs a new base. Core
    /// calls this with its ship lock held: keep it fast. The handle can be
    /// closed. Default: nothing.
    fn log_shipped(&self, handle: &Self::Handle, through: LogPosition) {
        let _ = (handle, through);
    }

    /// For [`ShipMode::Log`]: apply `records` in order to the database at
    /// `path`, a base copy that is not open. The first record starts at the
    /// position of the base, and each next one at the end of the one before
    /// it. Stamp nothing: the base has the key and the epoch. Runs on a
    /// blocking thread.
    ///
    /// Default: [`FleetError::NotReplicated`].
    ///
    /// # Errors
    ///
    /// A [`FleetError`] when a record does not apply. Core then keeps the
    /// database it had and publishes nothing.
    fn replay_log(
        &self,
        key: &FleetDbKey,
        path: &Path,
        records: &[LogRecord],
    ) -> Result<(), FleetError> {
        let _ = (path, records);
        Err(FleetError::NotReplicated { name: key.name() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine that keeps every default method.
    struct Bare;

    #[derive(Clone)]
    struct BareHandle;

    impl FleetEngine for Bare {
        type Handle = BareHandle;

        async fn open(
            &self,
            _: &FleetDbKey,
            _: &Path,
            _: Option<FencingToken>,
        ) -> Result<BareHandle, FleetError> {
            Ok(BareHandle)
        }

        fn close(&self, _: &BareHandle) {}

        fn in_use(&self, _: &BareHandle) -> bool {
            false
        }

        async fn snapshot(
            &self,
            _: &BareHandle,
            _: &Path,
            _: &Path,
        ) -> Result<Vec<PathBuf>, FleetError> {
            Ok(Vec::new())
        }

        fn remove(&self, _: &FleetDbKey, _: &Path) -> Result<bool, FleetError> {
            Ok(false)
        }

        fn resident_bytes(&self, _: &BareHandle) -> u64 {
            0
        }

        fn ship_mode(&self) -> ShipMode {
            ShipMode::Rebuild
        }
    }

    #[test]
    fn each_mode_has_a_name_and_an_interval() {
        let generations = ShipMode::Generations {
            every: Duration::from_secs(30),
        };
        assert_eq!(generations.name(), "generations");
        assert_eq!(generations.every(), Some(Duration::from_secs(30)));
        assert_eq!(
            ShipMode::Generations {
                every: Duration::ZERO
            }
            .every(),
            Some(Duration::from_secs(1)),
            "zero ships every second"
        );
        assert_eq!(ShipMode::Rebuild.name(), "rebuild");
        assert_eq!(ShipMode::Rebuild.every(), None);
        assert_eq!(format!("{generations:?}"), "Generations { every: 30s }");
        assert_eq!(format!("{:?}", ShipMode::Rebuild), "Rebuild");
    }

    #[test]
    fn the_log_mode_has_a_name_an_interval_and_a_base_interval() {
        let log = ShipMode::Log {
            every: Duration::from_secs(2),
            base_every: Duration::from_hours(1),
        };
        assert_eq!(log.name(), "log");
        assert_eq!(log.every(), Some(Duration::from_secs(2)));
        assert_eq!(log.base_every(), Some(Duration::from_hours(1)));
        assert!(log.ships_generations());
        assert_eq!(format!("{log:?}"), "Log { every: 2s, base_every: 3600s }");
        let tight = ShipMode::Log {
            every: Duration::ZERO,
            base_every: Duration::ZERO,
        };
        assert_eq!(
            tight.every(),
            Some(Duration::from_secs(1)),
            "zero is a second"
        );
        assert_eq!(
            tight.base_every(),
            Some(Duration::from_secs(1)),
            "a base is never more often than the log"
        );
        let generations = ShipMode::Generations {
            every: Duration::from_secs(5),
        };
        assert!(generations.ships_generations());
        assert_eq!(generations.base_every(), None);
        assert!(!ShipMode::Rebuild.ships_generations());
    }

    #[test]
    fn a_log_position_orders_and_prints_as_its_number() {
        let (a, b) = (LogPosition::new(3), LogPosition::new(10));
        assert!(a < b);
        assert_eq!(b.get(), 10);
        assert_eq!(a.to_string(), "3");
        assert_eq!(serde_json::to_string(&b).unwrap(), "10");
        let record = LogRecord::new(a, b, PathBuf::from("r"));
        assert_eq!((record.from, record.through), (a, b));
        let base = LogBase::new(vec![PathBuf::from("db")], a);
        assert_eq!(base.position, a);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn the_continuous_mode_names_its_shipper() {
        let mode = ShipMode::Continuous(Arc::new(WalShipper));
        assert_eq!(mode.name(), "continuous");
        assert_eq!(mode.every(), None);
        assert_eq!(format!("{mode:?}"), "Continuous(\"sqlite-wal\")");
    }

    #[tokio::test]
    async fn the_defaults_know_no_stamp_and_rebuild_nothing() {
        let key = FleetDbKey::Slot(3);
        let path = Path::new("db");
        assert_eq!(Bare.epoch_stamp(&key, path).unwrap(), None);
        assert!(matches!(
            Bare.rebuild(&key, path).await,
            Err(FleetError::NotReplicated { .. })
        ));
        assert!(Bare.sidecars(path).is_empty());
        assert_eq!(Bare.migrations_applied(), 0);
        assert!(!Bare.exists(Path::new("/no/such/db")));
        assert!(Bare.open(&key, path, None).await.is_ok());
        assert!(
            Bare.snapshot(&BareHandle, path, path)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!Bare.remove(&key, path).unwrap());
        assert_eq!(Bare.resident_bytes(&BareHandle), 0);
        assert!(!Bare.in_use(&BareHandle));
        Bare.close(&BareHandle);
    }

    #[tokio::test]
    async fn the_log_defaults_replicate_nothing() {
        let key = FleetDbKey::Slot(3);
        let path = Path::new("db");
        assert!(matches!(
            Bare.log_base(&BareHandle, path, path).await,
            Err(FleetError::NotReplicated { .. })
        ));
        assert!(matches!(
            Bare.read_log(&BareHandle, path, LogPosition::new(0), path)
                .await,
            Err(FleetError::NotReplicated { .. })
        ));
        assert!(matches!(
            Bare.replay_log(&key, path, &[]),
            Err(FleetError::NotReplicated { .. })
        ));
        Bare.log_shipped(&BareHandle, LogPosition::new(1));
    }
}
