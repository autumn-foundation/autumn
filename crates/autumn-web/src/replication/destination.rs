//! Where replicated bytes go: the object-store seam the replicator, the restore
//! planner and the periodic verifier all share (issue #1628).
//!
//! The trait is deliberately **blocking**. Every caller already runs off the
//! async runtime — the replicator does its file and `SQLite` work inside
//! `spawn_blocking`, and `autumn db replica restore` is a synchronous CLI with no
//! reactor at all — so a blocking seam is the one shape both can use without
//! either dragging a runtime into the other.
//!
//! Two implementations ship:
//!
//! * [`FileDestination`] — a directory. Not a test double: a second disk, an NFS
//!   or SSHFS mount, or a bind-mounted volume is a legitimate offsite target, and
//!   it is what makes the end-to-end proof of the whole loop run in the ordinary
//!   `cargo test` lane with no container and no network.
//! * [`super::s3::S3Destination`] — any S3-compatible endpoint, under the
//!   `http-client` feature.

// autumn-panic-gate: durability-critical module — production code path must be
// panic-free. See CONTRIBUTING.md "Request-path panic gate". Justify exceptions
// with #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::fmt;
use std::path::{Path, PathBuf};

/// Failure modes of a replica destination.
///
/// Deliberately credential-free: a variant carries an operation name, an HTTP
/// status, a provider error code and a key — never a URL with credentials in it,
/// never a header, never a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DestinationError {
    /// The object does not exist.
    NotFound {
        /// The key that was requested.
        key: String,
    },
    /// Local I/O against the destination (or a staging file) failed.
    Io {
        /// What was being attempted.
        op: &'static str,
        /// I/O detail.
        detail: String,
    },
    /// The remote endpoint returned a non-success status.
    Remote {
        /// What was being attempted.
        op: &'static str,
        /// HTTP status code.
        status: u16,
        /// Provider error code, when the response body carried one.
        code: Option<String>,
    },
    /// The destination itself is misconfigured or refused the request before it
    /// was sent (bad endpoint, missing credential, unusable key).
    Rejected {
        /// Why.
        detail: String,
    },
    /// A newer ownership epoch owns this replica. The fence refused the
    /// write before it was sent.
    Fenced {
        /// The epoch of the writer.
        epoch: u64,
        /// The newest epoch the fence found.
        newest: u64,
    },
}

impl DestinationError {
    /// Build an [`Io`](Self::Io) mapper for `?` on a `std::io::Result`.
    pub(crate) fn io(op: &'static str) -> impl Fn(std::io::Error) -> Self {
        move |e| Self::Io {
            op,
            detail: e.to_string(),
        }
    }

    /// Whether this failure means "the object is simply not there", which the
    /// restore planner treats differently from a transport failure.
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound { .. })
    }
}

impl fmt::Display for DestinationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { key } => write!(f, "replica object {key:?} does not exist"),
            Self::Io { op, detail } => write!(f, "replica {op} failed: {detail}"),
            Self::Remote { op, status, code } => match code {
                Some(code) => write!(f, "replica {op} failed: HTTP {status} ({code})"),
                None => write!(f, "replica {op} failed: HTTP {status}"),
            },
            Self::Rejected { detail } => write!(f, "replica destination rejected: {detail}"),
            Self::Fenced { epoch, newest } => write!(
                f,
                "replica write refused: epoch {newest} owns this replica now, and this writer \
                 has epoch {epoch}"
            ),
        }
    }
}

impl std::error::Error for DestinationError {}

/// A flat key/value object store the replicator ships to and restores from.
///
/// Keys are `/`-separated, never absolute, and never contain `.` or `..`
/// segments — implementations must refuse anything else rather than escaping
/// their namespace.
pub trait ReplicaDestination: Send + Sync {
    /// A credential-free description for logs, health details and errors.
    fn describe(&self) -> String;

    /// Store `body` at `key`, replacing any existing object.
    ///
    /// # Errors
    ///
    /// See [`DestinationError`].
    fn put(&self, key: &str, body: &[u8]) -> Result<(), DestinationError>;

    /// Store the contents of `path` at `key`, streaming rather than buffering.
    ///
    /// # Errors
    ///
    /// See [`DestinationError`].
    fn put_file(&self, key: &str, path: &Path) -> Result<(), DestinationError>;

    /// Fetch `key` in full.
    ///
    /// # Errors
    ///
    /// See [`DestinationError`]; a missing object is
    /// [`DestinationError::NotFound`].
    fn get(&self, key: &str) -> Result<Vec<u8>, DestinationError>;

    /// Stream `key` into `path`, creating or truncating it.
    ///
    /// # Errors
    ///
    /// See [`DestinationError`].
    fn get_to_file(&self, key: &str, path: &Path) -> Result<(), DestinationError>;

    /// Every key under `prefix`, sorted ascending.
    ///
    /// # Errors
    ///
    /// See [`DestinationError`].
    fn list(&self, prefix: &str) -> Result<Vec<String>, DestinationError>;

    /// Remove `key`. Removing a key that does not exist is not an error.
    ///
    /// # Errors
    ///
    /// See [`DestinationError`].
    fn delete(&self, key: &str) -> Result<(), DestinationError>;
}

/// Reject a key that could escape the destination's namespace.
///
/// # Errors
///
/// Returns [`DestinationError::Rejected`] for an empty key, an absolute key, a
/// key with a `.`/`..`/empty segment, or one containing a backslash or NUL.
pub fn validate_key(key: &str) -> Result<(), DestinationError> {
    let reject = |detail: String| DestinationError::Rejected { detail };
    if key.is_empty() {
        return Err(reject("object key is empty".to_owned()));
    }
    if key.starts_with('/') {
        return Err(reject(format!("object key {key:?} must be relative")));
    }
    // A destination may be a directory. On Windows `\` and `:` are path syntax,
    // and `PathBuf::push` of a segment with a drive prefix replaces the path
    // instead of appending. Autumn never generates a key containing either.
    if key.contains('\\') || key.contains('\0') || key.contains(':') {
        return Err(reject(format!(
            "object key {key:?} contains an illegal character"
        )));
    }
    for segment in key.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(reject(format!(
                "object key {key:?} has an illegal path segment {segment:?}"
            )));
        }
    }
    Ok(())
}

/// One prefix of another destination. Each key must be under `root/`.
///
/// A fleet gives one to a sidecar engine, so the sidecar ships its own files
/// next to the primary's replica and cannot write any other key.
#[derive(Clone)]
pub struct ScopedDestination {
    inner: std::sync::Arc<dyn ReplicaDestination>,
    root: String,
    /// When it returns `true`, writes and deletes are refused.
    stop: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl fmt::Debug for ScopedDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedDestination")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl ScopedDestination {
    /// The keys under `root/` of `inner`.
    ///
    /// # Errors
    ///
    /// [`DestinationError::Rejected`] when `root` is not a valid key.
    pub fn new(
        inner: std::sync::Arc<dyn ReplicaDestination>,
        root: impl Into<String>,
    ) -> Result<Self, DestinationError> {
        let root = root.into();
        validate_key(&root)?;
        Ok(Self {
            inner,
            root,
            stop: None,
        })
    }

    /// Refuse writes and deletes once `stop` is set. Reads still work.
    #[must_use]
    pub fn stopped_by(self, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.stopped_when(std::sync::Arc::new(move || {
            stop.load(std::sync::atomic::Ordering::Acquire)
        }))
    }

    /// Refuse writes and deletes while `stop` returns `true`. The scope calls
    /// it before each write, so keep it fast. Reads still work.
    #[must_use]
    pub fn stopped_when(mut self, stop: std::sync::Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.stop = Some(stop);
        self
    }

    /// Whether the scope refuses writes now.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| stop())
    }

    /// The scope, with no `/` at the end. Each key starts with `root/`.
    #[must_use]
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The full key of `relative`, under the scope.
    ///
    /// # Errors
    ///
    /// [`DestinationError::Rejected`] when `relative` is not a valid key.
    pub fn key(&self, relative: &str) -> Result<String, DestinationError> {
        validate_key(relative)?;
        Ok(format!("{}/{relative}", self.root))
    }

    /// Whether `text` starts with `root/` and has more after it.
    fn under_root<'a>(&self, text: &'a str) -> Option<&'a str> {
        text.strip_prefix(self.root.as_str())?
            .strip_prefix('/')
            .filter(|rest| !rest.is_empty())
    }

    fn outside(&self, what: &str, text: &str) -> DestinationError {
        DestinationError::Rejected {
            detail: format!("{what} {text:?} is outside the scope {:?}", self.root),
        }
    }

    /// A valid key under `root/`. A listing skips a key with `.tmp-`, so a
    /// purge would not find it: such a key is refused too.
    fn admit(&self, key: &str) -> Result<(), DestinationError> {
        validate_key(key)?;
        if key.contains(".tmp-") {
            return Err(DestinationError::Rejected {
                detail: format!("object key {key:?} holds the staging mark \".tmp-\""),
            });
        }
        self.under_root(key)
            .map(|_| ())
            .ok_or_else(|| self.outside("object key", key))
    }

    /// [`admit`](Self::admit), and the scope is not stopped.
    fn admit_write(&self, key: &str) -> Result<(), DestinationError> {
        self.admit(key)?;
        if self.is_stopped() {
            return Err(DestinationError::Rejected {
                detail: format!(
                    "the scope {:?} is stopped: its database closed or lost its slot",
                    self.root
                ),
            });
        }
        Ok(())
    }

    /// `root/`, or a prefix under it with no `.` or `..` segment.
    fn admit_prefix(&self, prefix: &str) -> Result<(), DestinationError> {
        let exact = prefix.strip_prefix(self.root.as_str()) == Some("/");
        let inside = self
            .under_root(prefix)
            .is_some_and(|_| validate_key(prefix.trim_end_matches('/')).is_ok());
        if exact || inside {
            Ok(())
        } else {
            Err(self.outside("list prefix", prefix))
        }
    }
}

impl ReplicaDestination for ScopedDestination {
    fn describe(&self) -> String {
        format!("{} (scope {})", self.inner.describe(), self.root)
    }

    fn put(&self, key: &str, body: &[u8]) -> Result<(), DestinationError> {
        self.admit_write(key)?;
        self.inner.put(key, body)
    }

    fn put_file(&self, key: &str, path: &Path) -> Result<(), DestinationError> {
        self.admit_write(key)?;
        self.inner.put_file(key, path)
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, DestinationError> {
        self.admit(key)?;
        self.inner.get(key)
    }

    fn get_to_file(&self, key: &str, path: &Path) -> Result<(), DestinationError> {
        self.admit(key)?;
        self.inner.get_to_file(key, path)
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, DestinationError> {
        self.admit_prefix(prefix)?;
        self.inner.list(prefix)
    }

    fn delete(&self, key: &str) -> Result<(), DestinationError> {
        self.admit_write(key)?;
        self.inner.delete(key)
    }
}

/// Returns true when a directory can hold a key that starts with `prefix`.
/// `mark` is the directory key, then `/`. `verification/destination_list.rs`
/// proves that it never returns false for a directory that holds such a key.
fn may_hold(mark: &str, prefix: &str) -> bool {
    mark.starts_with(prefix) || prefix.starts_with(mark)
}

/// A destination backed by a local directory.
///
/// Writes are staged to a sibling temporary file and `rename`d into place, so a
/// crash mid-write leaves the previous object intact and never a half-written
/// one — the same all-or-nothing guarantee an object-store PUT gives.
#[derive(Debug, Clone)]
pub struct FileDestination {
    root: PathBuf,
}

impl FileDestination {
    /// Target `root`, creating it if needed.
    ///
    /// # Errors
    ///
    /// Returns [`DestinationError::Io`] when `root` cannot be created.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, DestinationError> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(DestinationError::io("create destination root"))?;
        Ok(Self { root })
    }

    /// The directory this destination writes under.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, key: &str) -> Result<PathBuf, DestinationError> {
        validate_key(key)?;
        let mut path = self.root.clone();
        for segment in key.split('/') {
            path.push(segment);
        }
        Ok(path)
    }

    /// Write `write_body` to `key` through a temp file + rename.
    fn atomic_write(
        &self,
        key: &str,
        write_body: impl FnOnce(&mut std::fs::File) -> Result<(), DestinationError>,
    ) -> Result<(), DestinationError> {
        let path = self.path_for(key)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(DestinationError::io("create key directory"))?;
        }
        // Random and created with O_EXCL: the directory may be shared (NFS, bind
        // mount), and a predictable staging name could be pre-created as a
        // symlink that this process would then write through.
        let mut staging = path.clone();
        let mut name = staging.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".tmp-{:016x}", rand::random::<u64>()));
        staging.set_file_name(name);

        {
            let mut file = std::fs::File::create_new(&staging)
                .map_err(DestinationError::io("create object"))?;
            write_body(&mut file)?;
            file.sync_all()
                .map_err(DestinationError::io("fsync object"))?;
        }
        std::fs::rename(&staging, &path).map_err(DestinationError::io("publish object"))?;
        // Make the rename itself durable, which matters on removable and network
        // destinations.
        if let Some(parent) = path.parent()
            && let Ok(dir) = std::fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// Each object key that starts with `prefix`, in no order. Staging files
    /// and names that are not UTF-8 are not objects.
    ///
    /// The walk starts at the root and goes only into a directory that can
    /// hold such a key, so other trees are not read. It uses a stack, not
    /// recursion. There is no depth limit.
    ///
    /// The walk skips symlinks. A symlink in a shared destination would
    /// otherwise become an object whose `get` reads the target.
    fn collect(&self, prefix: &str) -> Result<Vec<String>, DestinationError> {
        let mut out = Vec::new();
        let mut key = String::new();
        // Each directory to read, with its key and then `/`. The root has an
        // empty key.
        let mut stack = vec![(self.root.clone(), String::new())];
        while let Some((dir, mark)) = stack.pop() {
            // Check again: the directory can become a symlink after its push.
            if dir != self.root
                && std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink())
            {
                continue;
            }
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(DestinationError::io("list objects")(e)),
            };
            for entry in entries {
                let entry = entry.map_err(DestinationError::io("list objects"))?;
                let file_type = entry
                    .file_type()
                    .map_err(DestinationError::io("list objects"))?;
                if file_type.is_symlink() {
                    continue;
                }
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                key.clear();
                key.push_str(&mark);
                key.push_str(&name);
                if file_type.is_dir() {
                    key.push('/');
                    if may_hold(&key, prefix) {
                        stack.push((entry.path(), key.clone()));
                    }
                } else if key.starts_with(prefix) && !key.contains(".tmp-") {
                    out.push(key.clone());
                }
            }
        }
        Ok(out)
    }
}

impl ReplicaDestination for FileDestination {
    fn describe(&self) -> String {
        format!("file://{}", self.root.display())
    }

    fn put(&self, key: &str, body: &[u8]) -> Result<(), DestinationError> {
        self.atomic_write(key, |file| {
            use std::io::Write as _;
            file.write_all(body)
                .map_err(DestinationError::io("write object"))
        })
    }

    fn put_file(&self, key: &str, path: &Path) -> Result<(), DestinationError> {
        self.atomic_write(key, |file| {
            let mut source =
                std::fs::File::open(path).map_err(DestinationError::io("open upload source"))?;
            std::io::copy(&mut source, file)
                .map(|_| ())
                .map_err(DestinationError::io("write object"))
        })
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, DestinationError> {
        let path = self.path_for(key)?;
        std::fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DestinationError::NotFound {
                    key: key.to_owned(),
                }
            } else {
                DestinationError::Io {
                    op: "read object",
                    detail: e.to_string(),
                }
            }
        })
    }

    fn get_to_file(&self, key: &str, path: &Path) -> Result<(), DestinationError> {
        let source_path = self.path_for(key)?;
        let mut source = std::fs::File::open(&source_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DestinationError::NotFound {
                    key: key.to_owned(),
                }
            } else {
                DestinationError::Io {
                    op: "read object",
                    detail: e.to_string(),
                }
            }
        })?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(DestinationError::io("create download directory"))?;
        }
        let mut target =
            std::fs::File::create(path).map_err(DestinationError::io("create download"))?;
        std::io::copy(&mut source, &mut target)
            .map(|_| ())
            .map_err(DestinationError::io("download object"))
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, DestinationError> {
        let mut keys = self.collect(prefix)?;
        keys.sort();
        Ok(keys)
    }

    fn delete(&self, key: &str) -> Result<(), DestinationError> {
        let path = self.path_for(key)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(DestinationError::Io {
                op: "delete object",
                detail: e.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_key_refuses_escapes() {
        assert!(validate_key("a/b/c.seg").is_ok());
        for bad in [
            "", "/abs", "a//b", "a/./b", "a/../b", "..", "a\\b", "a\0b", "C:/x",
        ] {
            assert!(validate_key(bad).is_err(), "key {bad:?} must be refused");
        }
    }

    #[test]
    fn file_destination_round_trips_and_lists_in_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        assert!(dest.describe().starts_with("file://"));

        dest.put("prod/generations/g1/segments/0000000001-1.seg", b"one")
            .expect("put");
        dest.put("prod/generations/g1/segments/0000000000-0.seg", b"zero")
            .expect("put");
        dest.put("prod/generations/g0/snapshot.json", b"{}")
            .expect("put");

        assert_eq!(
            dest.get("prod/generations/g1/segments/0000000000-0.seg")
                .expect("get"),
            b"zero"
        );
        assert_eq!(
            dest.list("prod/generations/g1/segments/").expect("list"),
            vec![
                "prod/generations/g1/segments/0000000000-0.seg".to_owned(),
                "prod/generations/g1/segments/0000000001-1.seg".to_owned(),
            ]
        );
        assert_eq!(dest.list("prod/generations/").expect("list").len(), 3);
    }

    #[test]
    fn file_destination_reports_a_missing_object_as_not_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        let err = dest.get("prod/missing").expect_err("must fail");
        assert!(err.is_not_found(), "unexpected error: {err}");
        assert!(dest.delete("prod/missing").is_ok(), "delete is idempotent");
    }

    #[test]
    fn file_destination_streams_files_both_ways() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path().join("dest")).expect("dest");
        let source = dir.path().join("snapshot.db");
        std::fs::write(&source, vec![7u8; 4096]).expect("write source");

        dest.put_file("prod/generations/g/snapshot.db.gz", &source)
            .expect("put_file");
        let back = dir.path().join("restored/snapshot.db");
        dest.get_to_file("prod/generations/g/snapshot.db.gz", &back)
            .expect("get_to_file");
        assert_eq!(std::fs::read(&back).expect("read"), vec![7u8; 4096]);
    }

    #[test]
    fn file_destination_refuses_a_traversing_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        assert!(matches!(
            dest.put("../escape", b"x"),
            Err(DestinationError::Rejected { .. })
        ));
    }

    fn scoped(dir: &Path) -> ScopedDestination {
        let inner = std::sync::Arc::new(FileDestination::new(dir).expect("dest"));
        ScopedDestination::new(inner, "prod/fleet/tenant/acme/duckdb").expect("scope")
    }

    #[allow(
        clippy::needless_pass_by_value,
        reason = "takes the result of a call in place"
    )]
    fn rejected<T>(result: Result<T, DestinationError>) -> bool {
        matches!(result, Err(DestinationError::Rejected { .. }))
    }

    #[test]
    fn a_scoped_destination_serves_keys_under_its_root() {
        let tmp = tempfile::tempdir().expect("tmp");
        let scope = scoped(tmp.path());
        assert_eq!(scope.root(), "prod/fleet/tenant/acme/duckdb");
        let key = scope.key("generations/g1/db").expect("key");
        assert_eq!(key, "prod/fleet/tenant/acme/duckdb/generations/g1/db");
        scope.put(&key, b"one").expect("put");
        assert_eq!(scope.get(&key).expect("get"), b"one");
        assert_eq!(
            scope.list("prod/fleet/tenant/acme/duckdb/").expect("list"),
            std::slice::from_ref(&key)
        );
        scope.delete(&key).expect("delete");
        assert!(
            scope
                .describe()
                .contains("scope prod/fleet/tenant/acme/duckdb")
        );
    }

    #[test]
    fn a_scoped_destination_refuses_keys_outside_its_root() {
        let tmp = tempfile::tempdir().expect("tmp");
        let scope = scoped(tmp.path());
        let outside = [
            // The primary's replica.
            "prod/fleet/tenant/acme/generations/g1/snapshot",
            "prod/fleet/tenant/acme/tombstone",
            // Another tenant.
            "prod/fleet/tenant/globex/duckdb/x",
            // A sibling that shares the text prefix.
            "prod/fleet/tenant/acme/duckdbx/x",
            // The root itself, and a way out of it.
            "prod/fleet/tenant/acme/duckdb",
            "prod/fleet/tenant/acme/duckdb/../generations/g1/snapshot",
            "/prod/fleet/tenant/acme/duckdb/x",
        ];
        let file = tmp.path().join("body");
        std::fs::write(&file, b"x").expect("body");
        for key in outside {
            assert!(rejected(scope.put(key, b"x")), "put {key}");
            assert!(rejected(scope.put_file(key, &file)), "put_file {key}");
            assert!(rejected(scope.get(key)), "get {key}");
            assert!(rejected(scope.get_to_file(key, &file)), "get_to_file {key}");
            assert!(rejected(scope.delete(key)), "delete {key}");
        }
        for prefix in [
            "",
            "prod/fleet/tenant/acme/",
            "prod/fleet/tenant/acme/duck",
            "prod/fleet/tenant/acme/duckdb",
            "prod/fleet/tenant/acme/duckdb/../",
        ] {
            assert!(rejected(scope.list(prefix)), "list {prefix:?}");
        }
        assert!(rejected(scope.key("../generations")));
        // A listing skips staging names, so a purge would miss the object.
        assert!(rejected(
            scope.put("prod/fleet/tenant/acme/duckdb/x.tmp-1", b"x")
        ));
        assert!(rejected(ScopedDestination::new(
            std::sync::Arc::new(FileDestination::new(tmp.path()).expect("dest")),
            "a/../b",
        )));
    }

    #[test]
    fn a_stopped_scope_refuses_writes_and_still_reads() {
        let tmp = tempfile::tempdir().expect("tmp");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let scope = scoped(tmp.path()).stopped_by(std::sync::Arc::clone(&stop));
        let key = scope.key("state").expect("key");
        scope.put(&key, b"one").expect("put");
        stop.store(true, std::sync::atomic::Ordering::Release);
        assert!(scope.is_stopped());
        let file = tmp.path().join("body");
        std::fs::write(&file, b"x").expect("body");
        assert!(rejected(scope.put(&key, b"two")));
        assert!(rejected(scope.put_file(&key, &file)));
        assert!(rejected(scope.delete(&key)));
        assert_eq!(scope.get(&key).expect("get"), b"one");
        assert_eq!(
            scope.list("prod/fleet/tenant/acme/duckdb/").expect("list"),
            [key]
        );
    }

    #[test]
    fn a_scoped_destination_streams_files_under_its_root() {
        let tmp = tempfile::tempdir().expect("tmp");
        let scope = scoped(tmp.path());
        let key = scope.key("generations/g1/acme.duckdb").expect("key");
        let source = tmp.path().join("source");
        std::fs::write(&source, b"rows").expect("source");
        scope.put_file(&key, &source).expect("put_file");
        let target = tmp.path().join("target");
        scope.get_to_file(&key, &target).expect("get_to_file");
        assert_eq!(std::fs::read(&target).expect("read"), b"rows");
        assert!(format!("{scope:?}").contains("prod/fleet/tenant/acme/duckdb"));
        assert!(!scope.is_stopped(), "no stop: writes are allowed");
    }

    /// Puts `x` at each key. Returns the keys it wrote.
    fn put_all(dest: &FileDestination, keys: &[&str]) -> Vec<String> {
        for key in keys {
            dest.put(key, b"x").expect("put");
        }
        let mut keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
        keys.sort();
        keys
    }

    /// A key with `depth` directories, under `top`.
    fn deep_key(top: &str, depth: usize) -> String {
        let dirs: Vec<String> = (0..depth).map(|i| format!("d{i}")).collect();
        [top, &dirs.join("/"), "f"].join("/")
    }

    /// #3918: a deep tree next to the prefix does not stop the list.
    #[test]
    fn file_destination_lists_a_prefix_next_to_a_deep_sibling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        let ours = "app/dev/fleet/tenant/acme/generations/g/snapshot";
        dest.put(ours, b"x").expect("put");
        dest.put(&deep_key("other", 16), b"x").expect("put");
        assert_eq!(
            dest.list("app/dev/fleet/tenant/acme/").expect("list"),
            [ours]
        );
        assert_eq!(dest.list("app/").expect("list"), [ours]);
    }

    /// #3918: the list includes a key more than 16 levels deep. This is also
    /// true for the empty prefix.
    #[test]
    fn file_destination_lists_a_deep_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        let deep = deep_key("app", 24);
        let keys = put_all(&dest, &[&deep, "app/x", "b"]);
        assert_eq!(
            dest.list("app/").expect("list"),
            [deep.clone(), "app/x".to_owned()]
        );
        assert_eq!(dest.list("").expect("list"), keys);
        assert_eq!(dest.list(&deep).expect("list"), [deep]);
    }

    /// The prefix is a text prefix, as on S3: it can end in a part of a
    /// segment.
    #[test]
    fn file_destination_lists_a_prefix_that_ends_in_a_segment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        put_all(&dest, &["a/acme/x", "a/acmex/y", "a/b/z", "ac"]);
        assert_eq!(dest.list("a/ac").expect("list"), ["a/acme/x", "a/acmex/y"]);
        assert_eq!(
            dest.list("a/acme").expect("list"),
            ["a/acme/x", "a/acmex/y"]
        );
        assert_eq!(dest.list("a/acme/").expect("list"), ["a/acme/x"]);
        assert_eq!(dest.list("a/acme/x").expect("list"), ["a/acme/x"]);
        assert_eq!(dest.list("a").expect("list").len(), 4);
        assert_eq!(dest.list("a/acme/x/").expect("list"), Vec::<String>::new());
        assert_eq!(dest.list("missing/").expect("list"), Vec::<String>::new());
    }

    /// A prefix never reads outside the root.
    #[test]
    fn file_destination_lists_nothing_outside_its_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("outside")).expect("mkdir");
        std::fs::write(dir.path().join("outside/secret"), b"x").expect("write");
        let dest = FileDestination::new(dir.path().join("dest")).expect("dest");
        dest.put("a/x", b"x").expect("put");
        for prefix in ["../", "../outside/", "/", "a/../", "a/./", "./a", "a//"] {
            assert_eq!(
                dest.list(prefix).expect("list"),
                Vec::<String>::new(),
                "prefix {prefix:?}"
            );
        }
    }

    /// A symlinked directory is not walked, also when it is on the path to
    /// the prefix.
    #[cfg(unix)]
    #[test]
    fn file_destination_does_not_list_through_a_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("outside/fleet")).expect("mkdir");
        std::fs::write(dir.path().join("outside/fleet/secret"), b"x").expect("write");
        let dest = FileDestination::new(dir.path().join("dest")).expect("dest");
        dest.put("app/x", b"x").expect("put");
        std::os::unix::fs::symlink(dir.path().join("outside"), dir.path().join("dest/link"))
            .expect("symlink");
        assert_eq!(dest.list("").expect("list"), ["app/x"]);
        assert_eq!(dest.list("link/").expect("list"), Vec::<String>::new());
        assert_eq!(
            dest.list("link/fleet/").expect("list"),
            Vec::<String>::new()
        );
    }

    /// The list does not open a directory that cannot hold a key with the
    /// prefix. The root user can read any directory. So the test asserts only
    /// when another user runs it.
    #[cfg(unix)]
    #[test]
    fn file_destination_does_not_open_a_sibling() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        put_all(&dest, &["app/x", "other/y"]);
        let locked = dir.path().join("other");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let opens = std::fs::read_dir(&locked).is_ok();
        let listed = dest.list("app/");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        if opens {
            return;
        }
        assert_eq!(listed.expect("list"), ["app/x"]);
    }

    /// A staging file is not an object.
    #[test]
    fn file_destination_does_not_list_a_staging_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        dest.put("app/x", b"x").expect("put");
        std::fs::write(dir.path().join("app/y.tmp-0123456789abcdef"), b"x").expect("write");
        assert_eq!(dest.list("app/").expect("list"), ["app/x"]);
    }

    /// A name that is not UTF-8 is not a key. Its directory is not walked.
    #[cfg(target_os = "linux")]
    #[test]
    fn file_destination_skips_a_name_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = FileDestination::new(dir.path()).expect("dest");
        dest.put("app/x", b"x").expect("put");
        let bad = dir
            .path()
            .join("app")
            .join(std::ffi::OsStr::from_bytes(b"b\xff"));
        std::fs::create_dir_all(&bad).expect("mkdir");
        std::fs::write(bad.join("y"), b"x").expect("write");
        assert_eq!(dest.list("").expect("list"), ["app/x"]);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// The pruned walk lists the same keys as a filter of all keys.
        #[test]
        fn file_destination_list_is_a_prefix_filter(
            keys in proptest::collection::vec(
                proptest::collection::vec(
                    proptest::prop_oneof!["a", "b", "ab", "ba"],
                    1..5,
                ),
                0..12,
            ),
            prefix in "[ab/]{0,7}",
        ) {
            let dir = tempfile::tempdir().expect("tempdir");
            let dest = FileDestination::new(dir.path()).expect("dest");
            let mut stored = Vec::new();
            for key in keys {
                let key = key.join("/");
                let path = dest.path_for(&key).expect("path");
                // A key cannot be both a file and a directory.
                let written = path
                    .parent()
                    .is_some_and(|parent| std::fs::create_dir_all(parent).is_ok())
                    && std::fs::write(&path, b"x").is_ok();
                if written && !stored.contains(&key) {
                    stored.push(key);
                }
            }
            let mut want: Vec<String> =
                stored.into_iter().filter(|k| k.starts_with(&prefix)).collect();
            want.sort();
            proptest::prop_assert_eq!(dest.list(&prefix).expect("list"), want);
        }
    }
}
