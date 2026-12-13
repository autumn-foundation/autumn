//! The `[retention]` section.

use serde::Deserialize;

use super::error::ConfigError;

/// `[retention]` — one retention window per framework-owned dataset
/// (issue #1605).
///
/// Autumn creates and fills tables and stores the application never asked
/// for: the job queue and its tracking records, idempotency replay records,
/// sticky experiment assignments, webhook replay markers, sessions, and audit
/// archives. Being batteries-included means owning their lifecycle. This
/// section is the single place an operator declares how long each of those
/// datasets is kept; the framework then enforces it on a recurring in-process
/// sweep with no external cron.
///
/// Every window defaults to `None`, which means **exactly today's behavior**
/// for that dataset — nothing is swept and no sweep task is even registered
/// unless at least one window is set.
///
/// # `autumn.toml` example
///
/// ```toml
/// [retention]
/// sweep_interval         = "1h"    # how often the sweep runs (default "1h")
/// job_history            = "90d"   # terminal rows in `autumn_jobs`
/// commit_hooks           = "30d"   # terminal `#[after_commit]` hook rows
/// job_tracking           = "7d"    # `autumn_job_tracking` records
/// idempotency            = "2d"    # stored idempotency responses
/// experiment_assignments = "365d"  # `autumn_experiment_assignments`
/// webhook_replay         = "3d"    # inbound webhook replay markers
/// sessions               = "30d"   # server-side session records
/// audit_archives         = "400d"  # JSONL audit archive entries
/// custom_domains         = "30d"   # tenant domains never verified since
/// ```
///
/// Durations use the same syntax as `#[scheduled(every = ...)]`: `s`/`m`/`h`/
/// `d`, optionally compound (`"1h 30m"`).
///
/// See `docs/guide/data-retention.md` for the full dataset table, the
/// precedence rule against `jobs.tracking.ttl_secs` / `idempotency.ttl_secs`,
/// and the `autumn db retention` CLI.
#[derive(Debug, Clone, Deserialize)]
pub struct RetentionConfig {
    /// How often the framework retention sweep runs. Default: `"1h"`.
    ///
    /// Only consulted when at least one dataset window is set — with none set
    /// no sweep task is registered at all.
    #[serde(default = "default_retention_sweep_interval")]
    pub sweep_interval: String,

    /// Terminal (`completed`/`failed`/`discarded`) rows in `autumn_jobs`,
    /// measured from `finished_at`. Unset (default): job history is kept
    /// forever.
    ///
    /// Live rows — enqueued, running, or retrying — are never touched
    /// regardless of age, and neither is a row still holding a
    /// `#[job(unique, unique_for_ms = ...)]` dedup key. Note that `failed` is
    /// also the dead-letter state a `autumn jobs retry` replays from, so a
    /// window here bounds how long a dead letter stays replayable; see
    /// `docs/guide/data-retention.md`.
    #[serde(default)]
    pub job_history: Option<String>,

    /// Terminal rows in the `#[after_commit]` hook queue,
    /// `autumn_repository_commit_hooks`, measured from `finished_at`. Unset
    /// (default): kept forever.
    #[serde(default)]
    pub commit_hooks: Option<String>,

    /// `autumn_job_tracking` progress/result records, measured from
    /// `updated_at`. Unset (default): rows live until their
    /// `jobs.tracking.ttl_secs` expiry, which the existing sweep already
    /// enforces.
    ///
    /// When both are set the **shorter** bound wins; see
    /// `docs/guide/data-retention.md`.
    #[serde(default)]
    pub job_tracking: Option<String>,

    /// Stored idempotency-key responses, measured from when they were
    /// written. Unset (default): records live for `idempotency.ttl_secs`.
    ///
    /// Idempotency backends expire their own records, so this window is
    /// enforced by capping the record TTL at write time rather than by a
    /// sweep. When both are set the **shorter** bound wins.
    #[serde(default)]
    pub idempotency: Option<String>,

    /// Sticky `autumn_experiment_assignments` rows, measured from
    /// `assigned_at`. Unset (default): assignments are kept forever.
    #[serde(default)]
    pub experiment_assignments: Option<String>,

    /// Inbound webhook replay markers, measured from when they were
    /// recorded. Unset (default): markers live for the endpoint's
    /// `replay_window_secs`.
    ///
    /// Enforced by capping the marker TTL, as for [`Self::idempotency`].
    #[serde(default)]
    pub webhook_replay: Option<String>,

    /// Server-side session records, measured from their last write. Unset
    /// (default): the session backend's own expiry applies (which, for the
    /// in-memory store, is no expiry at all).
    #[serde(default)]
    pub sessions: Option<String>,

    /// Entries in the JSONL audit archive, measured from each event's
    /// `timestamp`. Unset (default): audit archives are kept forever.
    ///
    /// Enforced by rewriting the archive file in place (atomically), so it
    /// only applies to sinks that support purging — today
    /// [`crate::audit::JsonlFileAuditSink`].
    #[serde(default)]
    pub audit_archives: Option<String>,

    /// Tenant custom-domain registrations that never reached DNS
    /// verification, measured from registration. Unset (default): a pending
    /// registration is kept until the app offboards it.
    ///
    /// Never touches a domain that verified: an active domain is live
    /// configuration, not aged data. Orphaned certificates — a stored pair for
    /// a hostname no longer registered — are pruned by the same sweep
    /// regardless of this window, since there is no record left to age.
    #[serde(default)]
    pub custom_domains: Option<String>,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            sweep_interval: default_retention_sweep_interval(),
            job_history: None,
            commit_hooks: None,
            job_tracking: None,
            idempotency: None,
            experiment_assignments: None,
            webhook_replay: None,
            sessions: None,
            audit_archives: None,
            custom_domains: None,
        }
    }
}

pub(super) fn default_retention_sweep_interval() -> String {
    "1h".to_owned()
}

impl RetentionConfig {
    /// Every `(config key, window)` pair, in the order the CLI reports them.
    ///
    /// The single source of truth that keeps the config surface, the dataset
    /// registry in [`crate::data_retention`], the CLI report, and the docs
    /// table from drifting apart: adding a field here without adding the
    /// matching dataset fails a test in `crate::data_retention`.
    #[must_use]
    pub fn windows(&self) -> [(&'static str, Option<&str>); 9] {
        [
            ("job_history", self.job_history.as_deref()),
            ("commit_hooks", self.commit_hooks.as_deref()),
            ("job_tracking", self.job_tracking.as_deref()),
            ("idempotency", self.idempotency.as_deref()),
            (
                "experiment_assignments",
                self.experiment_assignments.as_deref(),
            ),
            ("webhook_replay", self.webhook_replay.as_deref()),
            ("sessions", self.sessions.as_deref()),
            ("audit_archives", self.audit_archives.as_deref()),
            ("custom_domains", self.custom_domains.as_deref()),
        ]
    }

    /// `true` when at least one dataset declares a retention window.
    ///
    /// When this is `false` no sweep task is registered and no framework
    /// behavior changes — AC #1's "leaving a dataset unset preserves today's
    /// behavior exactly", enforced structurally rather than by each sweeper
    /// remembering to check.
    #[must_use]
    pub fn any_window_configured(&self) -> bool {
        self.windows().iter().any(|(_, window)| window.is_some())
    }

    /// The configured window for one dataset key, already parsed.
    ///
    /// Returns `None` both when the dataset is unset and when its value does
    /// not parse — [`Self::validate`] rejects the latter at boot, so a
    /// running app never reaches this with an unparseable value.
    #[must_use]
    pub fn window(&self, key: &str) -> Option<std::time::Duration> {
        self.windows()
            .into_iter()
            .find(|(name, _)| *name == key)
            .and_then(|(_, window)| window)
            .and_then(crate::task::parse_duration)
    }

    /// How often the sweep runs, already parsed. Falls back to one hour when
    /// unparseable ([`Self::validate`] rejects that at boot).
    #[must_use]
    pub fn sweep_interval_duration(&self) -> std::time::Duration {
        crate::task::parse_duration(&self.sweep_interval)
            .unwrap_or(std::time::Duration::from_secs(3_600))
    }

    /// Validate every declared window.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when a window (or the sweep
    /// interval) is not a valid duration string, or resolves to zero — a zero
    /// window would purge a dataset the instant it was written, which is
    /// never what an operator means and is not something to guess at.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (key, window) in self.windows() {
            let Some(raw) = window else { continue };
            // `parse_duration` returns `None` for zero too, so this one check covers both cases.
            let Some(parsed) = crate::task::parse_duration(raw) else {
                return Err(ConfigError::Validation(format!(
                    "retention.{key} = {raw:?} is not a valid non-zero duration: use a \
                     string like \"90d\", \"12h\", or \"1h 30m\". A zero window would \
                     purge the dataset as soon as it is written; remove the key entirely \
                     to keep today's behavior (see docs/guide/data-retention.md)"
                )));
            };
            // The sweep binds the cutoff as `make_interval(secs => $1)` with a `u32`. Reject a
            // longer window rather than clamp it, so the database applies the configured window.
            // `u32::MAX` seconds is about 136 years, so this only catches typos.
            if parsed.as_secs() > u64::from(u32::MAX) {
                return Err(ConfigError::Validation(format!(
                    "retention.{key} = {raw:?} is longer than the maximum supported \
                     retention window ({} years). Remove the key entirely to keep the \
                     data forever, which is what a window that long means in practice \
                     (see docs/guide/data-retention.md)",
                    u64::from(u32::MAX) / (365 * 86_400)
                )));
            }
        }

        // Validated even with no window set, so a typo is caught when it is written.
        if crate::task::parse_duration(&self.sweep_interval).is_none() {
            return Err(ConfigError::Validation(format!(
                "retention.sweep_interval = {:?} is not a valid non-zero duration: use a \
                 string like \"1h\" or \"30m\" (see docs/guide/data-retention.md)",
                self.sweep_interval
            )));
        }
        Ok(())
    }
}
