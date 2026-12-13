//! A small file engine for tests of the engine-agnostic fleet core.
//!
//! One database is one text file. Line 1 is the key name, line 2 is the
//! epoch stamp, and each later line is one value.
//!
//! In `ShipMode::Log`, the log position is the number of values. A log
//! record is the values after its start, one per line.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::db::fleet::FleetError;
use crate::db::fleet_engine::{FleetEngine, LogBase, LogPosition, LogRead, LogRecord, ShipMode};
use crate::fleet_layout::FleetDbKey;
use crate::lock::FencingToken;

/// A file engine. Each open database holds `bytes` of memory.
#[derive(Debug)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag breaks one rule for the kit"
)]
pub struct TextEngine {
    pub bytes: u64,
    /// When set, `open` does not check the key. A broken engine for the kit.
    pub skip_identity: bool,
    /// When set, `open` does not check or raise the epoch.
    pub skip_epoch: bool,
    /// When set, `remove` removes nothing.
    pub keep_on_remove: bool,
    /// When set, each snapshot adds a new line, also with no write.
    pub noisy_snapshot: bool,
    /// `Some`: `ShipMode::Generations` with this interval, or
    /// `ShipMode::Log` when `log` is set. `None`: `ShipMode::Rebuild`.
    pub every: Option<Duration>,
    /// `Some`: `ShipMode::Log` with this base interval.
    pub log: Option<Duration>,
    /// When set, `read_log` finds a gap: the log is gone.
    pub log_gap: AtomicBool,
    /// When set, `replay_log` applies nothing. A broken engine for the kit.
    pub skip_replay: bool,
    /// The last position `log_shipped` gave.
    pub shipped_through: AtomicU64,
    /// Records `replay_log` applied.
    pub replayed: AtomicU64,
    pub opens: AtomicU64,
    pub snapshots: AtomicU64,
    /// The path and the Tokio time of each snapshot, in order.
    pub snapshot_log: Mutex<Vec<(PathBuf, tokio::time::Instant)>>,
}

impl TextEngine {
    pub const fn new(bytes: u64) -> Self {
        Self {
            bytes,
            skip_identity: false,
            skip_epoch: false,
            keep_on_remove: false,
            noisy_snapshot: false,
            every: None,
            log: None,
            log_gap: AtomicBool::new(false),
            skip_replay: false,
            shipped_through: AtomicU64::new(0),
            replayed: AtomicU64::new(0),
            opens: AtomicU64::new(0),
            snapshots: AtomicU64::new(0),
            snapshot_log: Mutex::new(Vec::new()),
        }
    }

    /// Appends `value` to the database.
    pub fn write(handle: &TextHandle, value: &str) -> Result<(), String> {
        if handle.0.closed.load(Ordering::Acquire) {
            return Err("the handle is closed".to_owned());
        }
        let mut text = std::fs::read_to_string(&handle.0.path).map_err(|e| e.to_string())?;
        text.push_str(value);
        text.push('\n');
        std::fs::write(&handle.0.path, text).map_err(|e| e.to_string())
    }

    /// The values in the database.
    pub fn read(handle: &TextHandle) -> Result<Vec<String>, String> {
        let text = std::fs::read_to_string(&handle.0.path).map_err(|e| e.to_string())?;
        Ok(text.lines().skip(2).map(str::to_owned).collect())
    }
}

/// The open database of a [`TextEngine`].
#[derive(Debug, Clone)]
pub struct TextHandle(Arc<TextState>);

#[derive(Debug)]
pub struct TextState {
    path: PathBuf,
    users: AtomicUsize,
    closed: AtomicBool,
}

impl TextHandle {
    /// Marks the handle in use until the guard drops.
    pub fn checkout(&self) -> Checkout {
        self.0.users.fetch_add(1, Ordering::AcqRel);
        Checkout(Arc::clone(&self.0))
    }

    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }
}

/// A user of a [`TextHandle`].
pub struct Checkout(Arc<TextState>);

impl Drop for Checkout {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, Ordering::AcqRel);
    }
}

fn io(op: &'static str) -> impl FnOnce(std::io::Error) -> FleetError {
    move |e| FleetError::Io {
        op,
        detail: e.to_string(),
    }
}

impl FleetEngine for TextEngine {
    type Handle = TextHandle;

    async fn open(
        &self,
        key: &FleetDbKey,
        path: &Path,
        epoch: Option<FencingToken>,
    ) -> Result<TextHandle, FleetError> {
        let name = key.name();
        let epoch = epoch.map_or(0, FencingToken::get);
        if path.exists() {
            let text = std::fs::read_to_string(path).map_err(io("read database"))?;
            let mut lines = text.lines();
            let found = lines.next().unwrap_or_default().to_owned();
            let stamp: u64 = lines.next().unwrap_or("0").parse().unwrap_or(0);
            if !self.skip_identity && found != name {
                return Err(FleetError::Misplaced { name, found });
            }
            if self.skip_epoch {
                // A broken engine: no check, no stamp.
            } else if stamp > epoch && epoch > 0 {
                return Err(FleetError::NewerEpoch {
                    name,
                    epoch,
                    found: stamp,
                });
            }
            if epoch > stamp && !self.skip_epoch {
                let rest: Vec<&str> = text.lines().skip(2).collect();
                let mut body = format!("{found}\n{epoch}\n");
                for line in rest {
                    body.push_str(line);
                    body.push('\n');
                }
                std::fs::write(path, body).map_err(io("stamp database"))?;
            }
        } else {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io("create directory"))?;
            }
            std::fs::write(path, format!("{name}\n{epoch}\n")).map_err(io("create database"))?;
        }
        self.opens.fetch_add(1, Ordering::Relaxed);
        Ok(TextHandle(Arc::new(TextState {
            path: path.to_path_buf(),
            users: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        })))
    }

    fn close(&self, handle: &TextHandle) {
        handle.0.closed.store(true, Ordering::Release);
    }

    fn in_use(&self, handle: &TextHandle) -> bool {
        handle.0.users.load(Ordering::Acquire) > 0
    }

    async fn snapshot(
        &self,
        _handle: &TextHandle,
        path: &Path,
        dir: &Path,
    ) -> Result<Vec<PathBuf>, FleetError> {
        let file = path.file_name().ok_or_else(|| FleetError::Io {
            op: "snapshot database",
            detail: "the path has no file name".to_owned(),
        })?;
        let copy = dir.join(file);
        std::fs::copy(path, &copy).map_err(io("snapshot database"))?;
        let n = self.snapshots.fetch_add(1, Ordering::Relaxed);
        self.snapshot_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((path.to_path_buf(), tokio::time::Instant::now()));
        if self.noisy_snapshot {
            let mut text = std::fs::read_to_string(&copy).map_err(io("snapshot database"))?;
            {
                use std::fmt::Write as _;
                let _ = writeln!(text, "noise {n}");
            }
            std::fs::write(&copy, text).map_err(io("snapshot database"))?;
        }
        Ok(vec![copy])
    }

    fn remove(&self, _key: &FleetDbKey, path: &Path) -> Result<bool, FleetError> {
        if self.keep_on_remove {
            return Ok(path.exists());
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io("delete database")(e)),
        }
    }

    fn resident_bytes(&self, _handle: &TextHandle) -> u64 {
        self.bytes
    }

    fn ship_mode(&self) -> ShipMode {
        match (self.every, self.log) {
            (Some(every), Some(base_every)) => ShipMode::Log { every, base_every },
            (Some(every), None) => ShipMode::Generations { every },
            (None, _) => ShipMode::Rebuild,
        }
    }

    async fn log_base(
        &self,
        _handle: &TextHandle,
        path: &Path,
        dir: &Path,
    ) -> Result<LogBase, FleetError> {
        let file = path.file_name().ok_or_else(|| FleetError::Io {
            op: "snapshot database",
            detail: "the path has no file name".to_owned(),
        })?;
        // One read: the copy and the position agree.
        let text = std::fs::read_to_string(path).map_err(io("snapshot database"))?;
        let copy = dir.join(file);
        std::fs::write(&copy, &text).map_err(io("snapshot database"))?;
        self.snapshots.fetch_add(1, Ordering::Relaxed);
        let values = u64::try_from(text.lines().skip(2).count()).unwrap_or(u64::MAX);
        Ok(LogBase::new(vec![copy], LogPosition::new(values)))
    }

    async fn read_log(
        &self,
        _handle: &TextHandle,
        path: &Path,
        from: LogPosition,
        out: &Path,
    ) -> Result<LogRead, FleetError> {
        if self.log_gap.load(Ordering::Acquire) {
            return Ok(LogRead::Gap);
        }
        let text = std::fs::read_to_string(path).map_err(io("read log"))?;
        let values: Vec<&str> = text.lines().skip(2).collect();
        let start = usize::try_from(from.get()).unwrap_or(usize::MAX);
        match start.cmp(&values.len()) {
            std::cmp::Ordering::Greater => Ok(LogRead::Gap),
            std::cmp::Ordering::Equal => Ok(LogRead::Empty),
            std::cmp::Ordering::Less => {
                let mut body = values[start..].join("\n");
                body.push('\n');
                std::fs::write(out, body).map_err(io("write log"))?;
                Ok(LogRead::Written {
                    through: LogPosition::new(u64::try_from(values.len()).unwrap_or(u64::MAX)),
                })
            }
        }
    }

    fn log_shipped(&self, _handle: &TextHandle, through: LogPosition) {
        self.shipped_through.store(through.get(), Ordering::Release);
    }

    fn replay_log(
        &self,
        key: &FleetDbKey,
        path: &Path,
        records: &[LogRecord],
    ) -> Result<(), FleetError> {
        if self.skip_replay {
            return Ok(());
        }
        let mut text = std::fs::read_to_string(path).map_err(io("replay log"))?;
        for record in records {
            let have = u64::try_from(text.lines().skip(2).count()).unwrap_or(u64::MAX);
            if have != record.from.get() {
                return Err(FleetError::Restore {
                    name: key.name(),
                    detail: format!(
                        "the record starts at {} and the database holds {have} value(s)",
                        record.from
                    ),
                });
            }
            text.push_str(&std::fs::read_to_string(&record.file).map_err(io("replay log"))?);
            self.replayed.fetch_add(1, Ordering::Relaxed);
        }
        std::fs::write(path, text).map_err(io("replay log"))
    }

    fn epoch_stamp(&self, _key: &FleetDbKey, path: &Path) -> Result<Option<u64>, FleetError> {
        let text = std::fs::read_to_string(path).map_err(io("read database"))?;
        Ok(Some(
            text.lines().nth(1).unwrap_or("0").parse().unwrap_or(0),
        ))
    }

    /// Writes a database that holds one value, `rebuilt`.
    async fn rebuild(&self, key: &FleetDbKey, path: &Path) -> Result<(), FleetError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io("create directory"))?;
        }
        std::fs::write(path, format!("{}\n0\nrebuilt\n", key.name())).map_err(io("rebuild"))
    }
}

/// The `WARN` events of this thread while the value lives. Use it in a
/// current-thread test. It does not capture other threads.
pub struct Warnings {
    messages: Arc<std::sync::Mutex<Vec<String>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

impl std::fmt::Debug for Warnings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.messages().iter()).finish()
    }
}

impl Warnings {
    /// Starts the capture.
    pub fn capture() -> Self {
        use tracing_subscriber::layer::SubscriberExt as _;
        let messages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let layer = WarnLayer(Arc::clone(&messages));
        let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
        // The interest of a callsite is cached for the process. A test on
        // another thread with no subscriber can cache it as "never".
        tracing::callsite::rebuild_interest_cache();
        Self {
            messages,
            _guard: guard,
        }
    }

    /// The messages captured so far.
    pub fn messages(&self) -> Vec<String> {
        self.messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// How many messages hold `needle`.
    pub fn matching(&self, needle: &str) -> usize {
        self.messages()
            .iter()
            .filter(|message| message.contains(needle))
            .count()
    }
}

struct WarnLayer(Arc<std::sync::Mutex<Vec<String>>>);

struct MessageField<'a>(&'a mut String);

impl tracing::field::Visit for MessageField<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            *self.0 = format!("{value:?}");
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarnLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut message = String::new();
        event.record(&mut MessageField(&mut message));
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message);
    }
}
