//! The `[backup]` and `[replication]` sections.

use serde::Deserialize;

/// Top-level framework configuration.
///
/// All sections are optional -- missing sections use their defaults.
/// Deserialized from `autumn.toml` (TOML format).
///
/// # `autumn.toml` example
///
/// ```toml
/// [server]
/// port = 8080
///
/// [database]
/// url = "postgres://user:pass@db:5432/myapp"
/// pool_size = 20
/// ```
///
/// # Examples
///
/// ```rust
/// use autumn_web::config::AutumnConfig;
///
/// let config = AutumnConfig::default();
/// assert_eq!(config.server.port, 3000);
/// assert_eq!(config.database.pool_size, 10);
/// assert_eq!(config.log.level, "info");
/// assert_eq!(config.health.path, "/health");
/// ```
/// `[backup]` configuration section (issue #1619).
///
/// Groups database-backup destinations. Currently only an offsite S3-compatible
/// destination is supported. NOT feature-gated: this section (`[backup.offsite]`)
/// is recognized by every autumn-web build so a strict-config app compiled
/// WITHOUT the `storage` feature still accepts its own `autumn.toml` `[backup]`
/// keys (the offsite upload client lives in the CLI and is independent of the
/// storage feature).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BackupConfig {
    /// Offsite upload destination (`[backup.offsite]`). `None` (the default)
    /// means no offsite destination is configured; `autumn db backup --upload`
    /// then errors with configuration guidance rather than silently no-op'ing.
    ///
    /// Boxed so an unconfigured `[backup]` costs one pointer rather than the full
    /// [`OffsiteBackupConfig`] inline: `AutumnConfig` is held across awaits in the
    /// app-run future, and keeping this field small avoids bloating that future.
    #[serde(default)]
    pub offsite: Option<Box<OffsiteBackupConfig>>,
}

/// `[backup.offsite]` — an S3-compatible offsite backup destination (issue #1619).
///
/// Credentials are supplied by env-var *indirection* only: `s3.access_key_id_env`
/// / `s3.secret_access_key_env` name the environment variables the secrets are
/// read from at upload time. The secret values themselves never live in config,
/// argv, logs, or error messages.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OffsiteBackupConfig {
    /// S3-compatible connection + credential-indirection settings
    /// (`[backup.offsite.s3]`). Works against AWS S3 / `MinIO` / R2 / B2 / Garage.
    #[serde(default)]
    pub s3: OffsiteS3Config,

    /// Key prefix under which run directories are stored. Defaults to `""`
    /// (bucket root). Objects are keyed `{prefix}/{profile}/{timestamp}/{file}`.
    #[serde(default)]
    pub prefix: Option<String>,

    /// Independent remote retention: keep only the newest `N` uploaded runs per
    /// profile, pruning older ones *after* a verified upload. `None` (default)
    /// keeps all remote runs. Distinct from the local `--keep`.
    #[serde(default)]
    pub keep: Option<usize>,

    /// Upload after every successful `autumn db backup` even without `--upload`
    /// (the "configured default" upload, AC #1). Off by default.
    #[serde(default)]
    pub auto_upload: bool,

    /// Opt-in to pointing the offsite destination at the same bucket+endpoint as
    /// the app's user-facing blob storage (`[storage.s3]`). Off by default so a
    /// shared bucket is a deliberate choice (AC #3).
    #[serde(default)]
    pub allow_shared_bucket: bool,
}

/// `[backup.offsite.s3]` — S3-compatible connection settings for offsite backups.
///
/// A dedicated, NON-feature-gated mirror of the storage backend's S3 shape so the
/// `[backup]` section is available in every autumn-web build (the storage
/// module — and its `StorageS3Config` — only exist under the `storage` feature).
/// Credentials are named via `*_env` indirection, never inlined.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OffsiteS3Config {
    /// Target bucket.
    #[serde(default)]
    pub bucket: Option<String>,

    /// AWS region or region-shaped string (R2 uses `auto`). Used for the `SigV4`
    /// credential scope; many S3-compatible endpoints ignore it.
    #[serde(default)]
    pub region: Option<String>,

    /// Custom endpoint URL. Required for non-AWS providers (R2, `MinIO`, B2,
    /// Garage). Leave unset for AWS.
    #[serde(default)]
    pub endpoint: Option<String>,

    /// Environment variable the access-key id is read from.
    #[serde(default)]
    pub access_key_id_env: Option<String>,

    /// Environment variable the secret access key is read from.
    #[serde(default)]
    pub secret_access_key_env: Option<String>,

    /// Path-style addressing toggle (R2 / `MinIO` need this `true`).
    #[serde(default)]
    pub force_path_style: bool,
}

/// `[replication]` — continuous `SQLite` replication to an offsite destination
/// (issue #1628).
///
/// NOT feature-gated, for the same reason `[backup]` is not: a strict-config app
/// must accept its own `autumn.toml` keys whatever feature set it was compiled
/// with. The replication engine itself lives behind the `db` feature.
///
/// The section is absent by default. Present-but-`enabled = false` is the shape
/// a profile overlay wants: keep one destination definition in `autumn.toml` and
/// turn replication off for `dev`/`test`.
///
/// ```toml
/// [replication]
/// enabled = true
/// rpo_secs = 10
/// retention_hours = 168
///
/// [replication.s3]
/// bucket = "myapp-replicas"
/// region = "auto"
/// endpoint = "https://<account>.r2.cloudflarestorage.com"
/// access_key_id_env = "AUTUMN_REPLICA_ACCESS_KEY_ID"
/// secret_access_key_env = "AUTUMN_REPLICA_SECRET_ACCESS_KEY"
/// force_path_style = true
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct ReplicationConfig {
    /// Master switch. Off by default, so adding the section is not enough to
    /// start shipping — the operator must say so.
    #[serde(default)]
    pub enabled: bool,

    /// The recovery point objective in seconds: the steady-state upper bound on
    /// how much recently committed data a total loss of the machine costs.
    /// Defaults to 10 (AC #2).
    ///
    /// Replication is asynchronous. The host acknowledges a write before the
    /// replicator ships it. So a failover to another volume can lose an
    /// acknowledged write.
    #[serde(default = "default_rpo_secs")]
    pub rpo_secs: u64,

    /// How often the replicator ships, in seconds. Defaults to half the RPO
    /// (minimum one second) so the steady-state lag stays inside the contract.
    #[serde(default)]
    pub sync_interval_secs: Option<u64>,

    /// How old a generation may get before the replicator checkpoints and opens
    /// a fresh one. Bounds how many segments a restore replays. Default: 1 hour.
    #[serde(default = "default_snapshot_interval_secs")]
    pub snapshot_interval_secs: u64,

    /// How large the `-wal` file may grow before the replicator checkpoints.
    /// Default: 16 MiB.
    #[serde(default = "default_max_wal_bytes")]
    pub max_wal_bytes: u64,

    /// How far back a point-in-time restore must stay possible. Older
    /// generations are pruned. Default: 168 hours (7 days).
    #[serde(default = "default_retention_hours")]
    pub retention_hours: u64,

    /// How often to prove the replica restorable by actually restoring it into
    /// a scratch directory. `0` disables periodic verification. Default: 6 hours.
    #[serde(default = "default_verify_interval_secs")]
    pub verify_interval_secs: u64,

    /// Key prefix under the destination. Objects are keyed
    /// `{prefix}/{profile}/generations/…`. Defaults to the bucket/directory root.
    #[serde(default)]
    pub prefix: Option<String>,

    /// Opt in to pointing replication at the same bucket + endpoint as the app's
    /// user-facing blob storage (`[storage.s3]`). Off by default so a shared
    /// bucket — where a lifecycle rule written for user uploads could quietly
    /// expire the replicas — is a deliberate choice. Mirrors #1619.
    #[serde(default)]
    pub allow_shared_bucket: bool,

    /// S3-compatible destination (`[replication.s3]`). Mutually exclusive with
    /// [`path`](Self::path).
    #[serde(default)]
    pub s3: Option<ReplicationS3Config>,

    /// Filesystem destination: a directory to replicate into. A second disk, an
    /// NFS/SSHFS mount or a bind-mounted volume is a legitimate offsite target.
    /// Mutually exclusive with [`s3`](Self::s3).
    #[serde(default)]
    pub path: Option<String>,
}

impl Default for ReplicationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            rpo_secs: default_rpo_secs(),
            sync_interval_secs: None,
            snapshot_interval_secs: default_snapshot_interval_secs(),
            max_wal_bytes: default_max_wal_bytes(),
            retention_hours: default_retention_hours(),
            verify_interval_secs: default_verify_interval_secs(),
            prefix: None,
            allow_shared_bucket: false,
            s3: None,
            path: None,
        }
    }
}

impl ReplicationConfig {
    /// The effective ship interval: the explicit override, else half the RPO,
    /// never less than one second.
    #[must_use]
    pub fn sync_interval(&self) -> std::time::Duration {
        let secs = self
            .sync_interval_secs
            .unwrap_or_else(|| self.rpo_secs.div_euclid(2))
            .max(1);
        std::time::Duration::from_secs(secs)
    }

    /// The RPO as a duration, never zero.
    #[must_use]
    pub fn rpo(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.rpo_secs.max(1))
    }

    /// The periodic-verification interval, or `None` when disabled.
    #[must_use]
    pub fn verify_interval(&self) -> Option<std::time::Duration> {
        (self.verify_interval_secs > 0)
            .then(|| std::time::Duration::from_secs(self.verify_interval_secs))
    }

    /// Validate the section on its own terms, returning an operator-facing
    /// message for each problem. Only meaningful when `enabled`.
    #[must_use]
    pub fn validation_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if !self.enabled {
            return errors;
        }
        match (&self.s3, &self.path) {
            (Some(_), Some(_)) => errors.push(
                "[replication] configures both `s3` and `path`; pick exactly one destination"
                    .to_owned(),
            ),
            (None, None) => errors.push(
                "[replication] enabled = true but no destination is configured; add a \
                 [replication.s3] section (bucket/region/endpoint plus *_env credential \
                 indirection) or set `path` to a directory"
                    .to_owned(),
            ),
            (Some(s3), None) => {
                if s3.bucket.as_deref().unwrap_or("").trim().is_empty() {
                    errors.push("[replication.s3] bucket is unset".to_owned());
                }
                if s3
                    .access_key_id_env
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty()
                    || s3
                        .secret_access_key_env
                        .as_deref()
                        .unwrap_or("")
                        .trim()
                        .is_empty()
                {
                    errors.push(
                        "[replication.s3] needs access_key_id_env and secret_access_key_env \
                         (the NAMES of the environment variables the credentials are read \
                         from — never the credentials themselves)"
                            .to_owned(),
                    );
                }
            }
            (None, Some(path)) => {
                if path.trim().is_empty() {
                    errors.push("[replication] path is empty".to_owned());
                }
            }
        }
        if self.rpo_secs == 0 {
            errors.push("[replication] rpo_secs must be at least 1".to_owned());
        }
        // An interval longer than the RPO breaks the objective: `rpo_secs = 10` with
        // `sync_interval_secs = 60` can lose a minute of writes while the docs, health detail and
        // restore report still promise ten seconds.
        if let Some(interval) = self.sync_interval_secs
            && self.rpo_secs > 0
            && interval > self.rpo_secs
        {
            errors.push(format!(
                "[replication] sync_interval_secs ({interval}) must not exceed rpo_secs \
                 ({}): shipping less often than the objective cannot meet it",
                self.rpo_secs
            ));
        }
        if self.retention_hours == 0 {
            errors.push("[replication] retention_hours must be at least 1".to_owned());
        }
        if self.max_wal_bytes < 32 {
            errors.push(
                "[replication] max_wal_bytes must be at least 32 (the size of a WAL header)"
                    .to_owned(),
            );
        }
        errors
    }
}

/// `[replication.s3]` — S3-compatible destination for continuous replication.
///
/// Same credential posture as `[backup.offsite.s3]`: the secrets are named by
/// environment variable, never inlined into config, argv, logs, or errors.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReplicationS3Config {
    /// Target bucket.
    #[serde(default)]
    pub bucket: Option<String>,
    /// Region for the `SigV4` credential scope (R2 uses `auto`).
    #[serde(default)]
    pub region: Option<String>,
    /// Custom endpoint URL. Required for non-AWS providers.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Environment variable the access-key id is read from.
    #[serde(default)]
    pub access_key_id_env: Option<String>,
    /// Environment variable the secret access key is read from.
    #[serde(default)]
    pub secret_access_key_env: Option<String>,
    /// Path-style addressing toggle (R2 / `MinIO` need this `true`).
    #[serde(default)]
    pub force_path_style: bool,
}

/// Default RPO: at most ten seconds of potential data loss (#1628 AC #2).
pub(super) const fn default_rpo_secs() -> u64 {
    10
}

/// Default generation length: one hour.
pub(super) const fn default_snapshot_interval_secs() -> u64 {
    3600
}

/// Default WAL ceiling before a checkpoint: 16 MiB.
pub(super) const fn default_max_wal_bytes() -> u64 {
    16 * 1024 * 1024
}

/// Default point-in-time window: seven days.
pub(super) const fn default_retention_hours() -> u64 {
    168
}

/// Default restore-verification cadence: every six hours.
pub(super) const fn default_verify_interval_secs() -> u64 {
    21_600
}
