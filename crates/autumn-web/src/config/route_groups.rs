//! The `[route_groups]` section.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::roles::{ProcessRole, Role, RoleError, RolePreset, validate_role_presets};

/// `[route_groups]`: the route groups `autumn doctor` checks (#3544).
///
/// `autumn doctor --strict` fails when a group here is mounted by no
/// `[roles.<name>]` preset. The runtime does not read this section: it knows
/// the groups from the code.
///
/// ```toml
/// [route_groups]
/// manifest = "routes.json"          # autumn routes --format json > routes.json
/// declared = ["marketing", "app"]   # used when manifest is not set
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteGroupsConfig {
    /// Route groups, written by hand.
    #[serde(default)]
    pub declared: Vec<String>,
    /// Path to the output of `autumn routes --format json`. It wins over
    /// `declared`.
    #[serde(default)]
    pub manifest: Option<String>,
}

/// The groups in `groups` that no `[roles.<name>]` preset mounts (#3544), in
/// input order.
///
/// A preset over an HTTP base with no `mount` mounts every group. When no
/// preset serves HTTP, the built-in roles serve every group, and this returns
/// nothing. A built-in role is not counted when a preset serves HTTP, as for
/// [`derive_fleet_tiers`].
#[must_use]
pub fn groups_mounted_by_no_preset(
    roles: &BTreeMap<String, RolePreset>,
    groups: &[String],
) -> Vec<String> {
    if !roles.values().any(|preset| preset.base.serves_http()) {
        return Vec::new();
    }
    groups
        .iter()
        .filter(|group| !roles.values().any(|preset| preset.mounts_group(group)))
        .cloned()
        .collect()
}

/// The `[jobs.fleet] tiers` that `[roles.*]` declare: one tier for each preset
/// that runs job workers, in name order. A tier is the preset `pin`, else
/// `jobs_pin`. An empty tier drains every queue.
///
/// # Errors
///
/// Returns the first [`RoleError`] of an invalid preset.
pub fn derive_fleet_tiers(
    roles: &BTreeMap<String, RolePreset>,
    jobs_pin: &[String],
) -> Result<Vec<Vec<String>>, RoleError> {
    validate_role_presets(roles)?;
    Ok(roles
        .iter()
        .map(|(name, preset)| Role::from_preset(name, preset))
        .filter(|role| role.capabilities.job_workers)
        .map(|role| {
            role.pin()
                .map_or_else(|| jobs_pin.to_vec(), <[String]>::to_vec)
        })
        .collect())
}

/// Whether a `role` / `jobs.backend` combination is invalid because a split
/// (web/worker) role sits on a non-durable jobs backend.
///
/// A split role runs the HTTP tier and the job/scheduler tier in **separate
/// processes**, so it needs a jobs backend the two processes can share. Only the
/// recognized durable backends [`start_runtime`](crate::job::start_runtime)
/// dispatches to durably — exactly `"postgres"`, `"redis"`, or `"sqlite"` —
/// qualify. The `"sqlite"` queue is a table in the app's own database file, so
/// two processes on the **same host** share it; a `SQLite` deployment is
/// single-host by definition, and a multi-replica `SQLite` topology is already
/// refused at boot (issue #1907). Every
/// other value (the in-process `"local"` queue, a typo like `"postgresql"`, or a
/// blank backend) falls through to the per-process local runtime, where a
/// [`Web`](ProcessRole::Web) replica would enqueue into a queue no separate
/// worker can drain and a [`Worker`](ProcessRole::Worker) replica's queue starts
/// empty. The match is intentionally exact (no trim/case-fold) so this guard and
/// `start_runtime`'s dispatch agree precisely on which backends are durable.
///
/// The combined role is always valid because it enqueues and drains in one
/// process. Returns `true` when the combination is **invalid**.
///
/// This answers only the *backend shape*. `sqlite` also needs a file-backed
/// database to be shareable at all — see
/// [`split_role_requires_file_backed_sqlite`], which the boot guard checks
/// alongside this one.
#[must_use]
pub fn split_role_requires_durable_backend(role: ProcessRole, jobs_backend: &str) -> bool {
    role != ProcessRole::Combined && !matches!(jobs_backend, "postgres" | "redis" | "sqlite")
}

/// Whether a `SQLite` target is in memory rather than a file.
///
/// An in-memory database is private to the process that opened it — even the
/// `cache=shared` spellings, which share only within one process. Nothing
/// written by one process is visible to another.
///
/// Deliberately self-contained rather than calling `crate::db`'s equivalent:
/// that one is gated on the `sqlite` feature, and this has to answer for
/// `autumn doctor`, which reads a `sqlite://` config from a Postgres build.
/// The two must agree on the spellings; see
/// `crate::db::sqlite_target_is_any_in_memory`.
#[must_use]
pub fn is_in_memory_sqlite_target(url: &str) -> bool {
    if url.starts_with("file:") {
        return url == "file::memory:"
            || url.starts_with("file::memory:?")
            || url.contains("mode=memory");
    }
    let target = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
        .unwrap_or(url);
    // An empty target is in memory too: a bare `sqlite://` or `sqlite:` names
    // no file, and `crate::db::normalize_sqlite_target` turns it into
    // `:memory:` before handing it to `sqlite3_open`.
    target.is_empty()
        || target == ":memory:"
        || target == "file::memory:"
        || target.starts_with("file::memory:?")
        || target.contains("mode=memory")
}

/// Whether a split role on the `SQLite` jobs backend is invalid because the
/// database is in memory (issue #1907).
///
/// The `sqlite` queue is durable enough for a split web/worker topology only
/// because both processes open the same **file**. Against an in-memory target
/// each process gets its own database, so the web replica enqueues into a queue
/// the worker can never see and every job is silently stranded — the exact
/// failure [`split_role_requires_durable_backend`] exists to prevent, which it
/// cannot see because it is given only the backend name.
///
/// `None` for `database_url` answers `false`: a `sqlite` backend with no
/// database configured fails earlier, with its own error.
#[must_use]
pub fn split_role_requires_file_backed_sqlite(
    role: ProcessRole,
    jobs_backend: &str,
    database_url: Option<&str>,
) -> bool {
    role != ProcessRole::Combined
        && jobs_backend == "sqlite"
        && database_url.is_some_and(is_in_memory_sqlite_target)
}
