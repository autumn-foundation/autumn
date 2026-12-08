//! Database topology, process role, queue coverage and connectivity checks.

use autumn_web::config::{ProcessRole, Role};
use std::collections::BTreeSet;

use super::local_checks::tcp_reachable;
use super::plugins_deps::parse_applied_migration_tokens;
use super::role_sources::DeclaredQueuesManifestError;
use super::types::{CheckResult, CheckStatus};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DoctorReplicaFallback {
    #[default]
    FailReadiness,
    Primary,
}

impl DoctorReplicaFallback {
    pub(super) fn from_config_value(value: Option<&str>) -> Self {
        match value.unwrap_or("fail_readiness") {
            "primary" | "fallback_to_primary" | "fallback-to-primary" => Self::Primary,
            _ => Self::FailReadiness,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DoctorDatabaseTopology {
    pub primary_url: Option<String>,
    pub replica_url: Option<String>,
    /// The legacy `database.url` role, resolved separately from `primary_url`.
    ///
    /// `primary_url` above collapses `database.primary_url` and the legacy
    /// `database.url` into a single effective write URL (primary wins). But the
    /// backend-consistency rule must still see the legacy `url` as its own role:
    /// a config with `primary_url = "sqlite://…"` and `url = "postgres://…"` is a
    /// mixed-backend topology the app refuses to boot (finding F26). Carrying the
    /// legacy URL separately lets doctor delegate to
    /// [`autumn_web::config::database_backend_consistency`] with every role.
    pub legacy_url: Option<String>,
    pub auto_migrate_in_production: bool,
    pub replica_fallback: DoctorReplicaFallback,
}

pub(super) fn check_database_topology_contract(
    topology: &DoctorDatabaseTopology,
    is_production: bool,
) -> CheckResult {
    if topology.replica_url.is_some() && topology.primary_url.is_none() {
        return CheckResult {
            name: "database_topology",
            status: CheckStatus::Fail,
            detail: Some("replica role configured without a primary/write role".into()),
            hint: Some("Set database.primary_url or remove database.replica_url"),
        };
    }

    if is_production && topology.replica_url.is_some() && topology.auto_migrate_in_production {
        return CheckResult {
            name: "database_topology",
            status: CheckStatus::Fail,
            detail: Some(
                "unsafe migration ownership: production primary/replica topology cannot run migrations from every web replica"
                    .into(),
            ),
            hint: Some("Run `autumn migrate` as one primary-role job before starting web replicas"),
        };
    }

    if topology.primary_url.is_some() && topology.replica_url.is_some() {
        CheckResult {
            name: "database_topology",
            status: CheckStatus::Pass,
            detail: Some("primary and replica database roles configured".into()),
            hint: None,
        }
    } else if topology.primary_url.is_some() {
        CheckResult {
            name: "database_topology",
            status: CheckStatus::Pass,
            detail: Some("single primary database role configured".into()),
            hint: None,
        }
    } else {
        CheckResult {
            name: "database_topology",
            status: CheckStatus::Pass,
            detail: Some("database not configured".into()),
            hint: None,
        }
    }
}

/// The `process_role_backend` row. An unknown role fails here, as it fails
/// the boot (#3541). A valid role goes to [`check_split_topology_on_local`].
pub(super) fn check_process_role(
    role: &Result<Role, String>,
    jobs_backend: &str,
    database_url: Option<&str>,
) -> CheckResult {
    match role {
        Ok(role) => check_split_topology_on_local(role, jobs_backend, database_url),
        Err(message) => CheckResult {
            name: "process_role_backend",
            status: CheckStatus::Fail,
            detail: Some(format!("{message}; the app does not boot")),
            hint: Some(
                "Set AUTUMN_ROLE (or role in autumn.toml) to combined, web, worker or a declared [roles.<name>] preset",
            ),
        },
    }
}

/// Verify the selected process role is compatible with the jobs backend.
///
/// A split web/worker role runs the HTTP tier and the job/scheduler tier in
/// **separate processes**, so it needs a durable jobs backend the two processes
/// can share. Only the recognized durable backends
/// (`postgres`/`redis`/`sqlite`) qualify — `sqlite` because its queue is a table
/// both processes on the host open (issue #1907). Any other value — the
/// in-process `local` queue, a typo like `postgresql`, or a
/// blank backend — falls through to the per-process local runtime, where a web
/// replica's enqueue never reaches a worker replica's queue.
/// [`autumn_web::config::split_role_requires_durable_backend`] flags that invalid
/// combo; the app itself rejects it at startup, and doctor surfaces it up front.
///
/// A `[roles.<name>]` preset is checked on its base, as at boot (#3543). A
/// `combined` preset that runs no job workers counts as `web`.
pub(super) fn check_split_topology_on_local(
    role: &Role,
    jobs_backend: &str,
    database_url: Option<&str>,
) -> CheckResult {
    let backend = jobs_backend.trim();
    let label = role_label(role);
    let role = role.guard_base();
    // A split role shares the sqlite queue only through the same FILE. An in-memory target gives
    // each process its own database, so the web replica enqueues where no worker looks (#1907).
    if autumn_web::config::split_role_requires_file_backed_sqlite(role, backend, database_url) {
        return CheckResult {
            name: "process_role_backend",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "role={label} with jobs.backend=\"sqlite\" on an in-memory database: an in-memory \
                 SQLite target is private to each process, so a split web/worker topology would \
                 enqueue into a queue no worker process can see",
            )),
            hint: Some(
                "Point database.url at a sqlite:// FILE for a split web/worker role, or run the combined role",
            ),
        };
    }
    if autumn_web::config::split_role_requires_durable_backend(role, jobs_backend) {
        return CheckResult {
            name: "process_role_backend",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "role={label} with jobs.backend=\"{backend}\": a split web/worker role needs a \
                 durable (postgres/redis/sqlite) jobs backend; \"{backend}\" is not a recognized \
                 durable backend and falls through to the in-process `local` runtime, which cannot \
                 share a job queue across the separate web and worker processes",
            )),
            hint: Some(
                "Set jobs.backend = \"postgres\" (or redis, or sqlite on the single-host SQLite tier) for split web/worker roles, or run the combined role",
            ),
        };
    }
    let detail = if role == ProcessRole::Combined {
        format!("role={label}")
    } else {
        format!("role={label}, jobs.backend={backend}")
    };
    CheckResult {
        name: "process_role_backend",
        status: CheckStatus::Pass,
        detail: Some(detail),
        hint: None,
    }
}

/// `name`, or `name (base worker)` for a `[roles.<name>]` preset.
pub(super) fn role_label(role: &Role) -> String {
    if role.is_preset() {
        format!("{} (base {})", role.name(), role.base().as_str())
    } else {
        role.name().to_owned()
    }
}

/// Queue-pinning coverage report (issue #1623, AC6). When `jobs.pin` is set,
/// each process only claims jobs from the pinned queues. This check is
/// **INFORMATIONAL-ONLY**: it always returns [`CheckStatus::Pass`] and never
/// Warns or Fails, so `--strict` can never promote it. A config-only,
/// per-process `doctor` CLI structurally cannot soundly hard-fail on coverage —
/// it can't see sibling worker tiers (a valid multi-tier subset pin) and can't
/// see `#[job(queue = "…")]`-declared queues (which the runtime appends to the
/// effective schedule and drains), so any hard-fail it asserts false-positives
/// on valid deployments. The authoritative zero-coverage guard is instead the
/// runtime startup warning (`warn_pinned_uncovered_queues` in
/// `crates/autumn-web/src/job/local.rs`), which has the job registry and the real effective
/// schedule. This check only reports, for operator awareness, what this process
/// claims and which queues it does not.
///
/// Gated on the `job_workers` capability of the resolved [`Role`]. A role
/// with no job workers does not apply queue pinning. The check passes with a
/// note and does not evaluate the pin. A preset `pin` replaces `jobs.pin`
/// (#3543).
pub(super) fn check_queue_coverage(
    role: &Role,
    configured_queues: &[String],
    pin: &[String],
) -> CheckResult {
    if !role.capabilities().job_workers {
        let who = if role.base() == ProcessRole::Web {
            "web-only role".to_owned()
        } else {
            format!("role {}", role.name())
        };
        return CheckResult {
            name: "jobs_queue_coverage",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "{who} runs no job workers; queue pinning not applicable"
            )),
            hint: None,
        };
    }
    let pin = role.pin().unwrap_or(pin);

    if pin.is_empty() {
        return CheckResult {
            name: "jobs_queue_coverage",
            status: CheckStatus::Pass,
            detail: Some("no jobs.pin; drains all configured queues".to_string()),
            hint: None,
        };
    }

    let known: std::collections::HashSet<&str> =
        configured_queues.iter().map(String::as_str).collect();
    let pinned: std::collections::HashSet<&str> = pin.iter().map(String::as_str).collect();

    // Informational only, never Warn or Fail: one process cannot know what sibling tiers drain,
    // and `[jobs.queues]` omits `#[job(queue = "…")]` queues the runtime also drains. The runtime
    // startup warning (`warn_pinned_uncovered_queues`) is the authoritative guard.
    let unclaimed: Vec<&str> = configured_queues
        .iter()
        .map(String::as_str)
        .filter(|q| !pinned.contains(q))
        .collect();
    let unknown_pinned: Vec<&str> = pin
        .iter()
        .map(String::as_str)
        .filter(|q| !known.contains(q))
        .collect();

    let mut parts: Vec<String> = Vec::new();
    if unclaimed.is_empty() {
        parts.push(format!(
            "jobs.pin={pin:?} claims every configured queue {configured_queues:?}"
        ));
    } else {
        parts.push(format!(
            "jobs.pin={pin:?} does not claim configured queue(s): {} — ensure another \
             worker tier covers them (doctor sees only this process and cannot verify \
             topology-wide coverage)",
            unclaimed.join(", ")
        ));
    }
    if !unknown_pinned.is_empty() {
        parts.push(format!(
            "pinned queue(s) not in [jobs.queues]: {} — these may be #[job(queue = \"…\")]-\
             declared queues that the runtime drains (doctor is config-only and cannot verify)",
            unknown_pinned.join(", ")
        ));
    }
    parts.push(
        "informational only: the runtime startup warning is the authoritative queue-coverage check"
            .to_string(),
    );
    CheckResult {
        name: "jobs_queue_coverage",
        status: CheckStatus::Pass,
        detail: Some(parts.join("; ")),
        hint: None,
    }
}

/// A declared fleet topology (#1756): the `jobs.pin` of every worker tier in the
/// deployment. Each inner `Vec` is one tier's pin; an **empty** inner `Vec` is an
/// *unpinned* tier that drains every queue. Declared by the operator under
/// `[jobs.fleet] tiers = [["critical"], ["bulk", "default"]]`.
///
/// This is the input that makes a `--strict` hard-fail SOUND: with every tier's
/// pin known, doctor reasons about **topology-wide** (union) coverage instead of
/// a single process, so a valid multi-tier subset split is no longer mistaken for
/// a gap. Absent this declaration the coverage check stays informational-only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct FleetTopology {
    pub(super) tiers: Vec<Vec<String>>,
    /// `[jobs.fleet] tiers` was present but not a list of lists, so no topology
    /// could be read from it. Reported as a failure rather than treated as
    /// "nothing declared" — see [`resolve_fleet_topology_with_pin`].
    ///
    /// [`resolve_fleet_topology_with_pin`]: super::role_sources::resolve_fleet_topology_with_pin
    pub(super) malformed: bool,
    /// The tiers come from `[roles.*]`, not from `[jobs.fleet] tiers` (#3543).
    pub(super) derived: bool,
}

impl FleetTopology {
    /// A topology that could not be parsed. Carries no tiers, so it can never be
    /// mistaken for coverage.
    pub(super) const fn malformed() -> Self {
        Self {
            tiers: Vec::new(),
            malformed: true,
            derived: false,
        }
    }

    /// At least one declared tier runs job workers. A topology with no tiers
    /// declares nothing coverable, so it cannot prove a gap.
    const fn runs_any_worker(&self) -> bool {
        !self.tiers.is_empty()
    }

    /// `true` when any tier is unpinned (empty pin) — such a tier drains every
    /// queue, so union coverage is total.
    pub(super) fn has_unpinned_tier(&self) -> bool {
        self.tiers.iter().any(Vec::is_empty)
    }

    /// The union of all pinned queue names across every tier.
    fn pinned_union(&self) -> BTreeSet<String> {
        self.tiers.iter().flatten().cloned().collect()
    }
}

/// Topology-aware queue-coverage check (#1756). Restores a **sound** `--strict`
/// hard-fail on top of the informational-only per-process report.
///
/// When the operator declares the fleet topology (`[jobs.fleet] tiers`) — and,
/// via a jobs manifest or inline list, the compiled `#[job(queue = "…")]` set —
/// doctor can PROVE a genuine zero-coverage gap: it computes the queues that must
/// be drained (configured `[jobs.queues]` ∪ job-declared) and the queues covered
/// by the union of all tier pins, then FAILS only if some needed queue is drained
/// by no tier anywhere. This has zero false positives on valid deployments:
///
/// * a valid multi-tier subset split (one tier `critical`, another
///   `bulk,default`) has full union coverage → Pass;
/// * a queue named in a pin but absent from `[jobs.queues]` (a job-declared
///   queue) is in the needed set only when the manifest surfaces it, and is
///   covered by the pinning tier either way → never a false fail.
///
/// **Regression guard:** when no fleet topology is declared (`fleet == None`)
/// this delegates verbatim to the informational-only [`check_queue_coverage`],
/// so absent the topology input the check behaves exactly as it does today.
pub(super) fn check_queue_coverage_topology(
    role: &Role,
    configured_queues: &[String],
    pin: &[String],
    declared_queues: &[String],
    fleet: Option<&FleetTopology>,
    declared_queues_manifest_error: Option<&DeclaredQueuesManifestError>,
) -> CheckResult {
    // A corrupt manifest's declared set is unknown: Fail rather than guess a narrower one (#2419).
    if let Some(err) = declared_queues_manifest_error {
        return CheckResult {
            name: "jobs_queue_coverage",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "[jobs.fleet] manifest at `{}` is corrupt ({}), so doctor cannot \
                 determine the #[job(queue)]-declared queue set and refuses to \
                 guess rather than silently narrowing it",
                err.manifest_path, err.detail
            )),
            hint: Some(
                "Regenerate the manifest with `autumn jobs manifest`, or unset \
                 `[jobs.fleet] manifest` to fall back to `declared_queues`",
            ),
        };
    }
    // A malformed `tiers` fails rather than reading as "no topology". With no topology the check
    // stays informational: it can hard-fail only once a topology makes coverage provable.
    if let Some(fleet) = fleet.filter(|f| f.malformed) {
        let _ = fleet;
        return CheckResult {
            name: "jobs_queue_coverage",
            status: CheckStatus::Fail,
            detail: Some(
                "[jobs.fleet] tiers is present but is not a list of lists, so no fleet \
                 topology could be read and topology-wide queue coverage cannot be checked"
                    .to_string(),
            ),
            hint: Some(
                "Write one list per worker tier, e.g. tiers = [[\"critical\"], [\"bulk\", \"default\"]] — a flat list like tiers = [\"critical\"] is a single tier's pin, not a topology",
            ),
        };
    }
    let Some(fleet) = fleet.filter(|f| f.runs_any_worker()) else {
        return check_queue_coverage(role, configured_queues, pin);
    };

    // Declared queues only add to the needed set, so a missing or partial manifest cannot
    // manufacture a gap.
    let needed: BTreeSet<String> = configured_queues
        .iter()
        .chain(declared_queues.iter())
        .cloned()
        .collect();

    // Covered is the union of every tier's pin; an unpinned tier drains everything.
    let gap: Vec<String> = if fleet.has_unpinned_tier() {
        Vec::new()
    } else {
        let covered = fleet.pinned_union();
        needed
            .iter()
            .filter(|q| !covered.contains(*q))
            .cloned()
            .collect()
    };

    let tier_count = fleet.tiers.len();
    let source = if fleet.derived {
        ", derived from [roles.*]"
    } else {
        ""
    };
    if gap.is_empty() {
        CheckResult {
            name: "jobs_queue_coverage",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "declared fleet topology ({tier_count} tier(s){source}) drains every needed queue {:?} \
                 (configured + #[job(queue)]-declared); coverage is provable topology-wide",
                needed.iter().collect::<Vec<_>>()
            )),
            hint: None,
        }
    } else if fleet.derived {
        // Derived tiers list only the presets. A tier that runs as a plain
        // built-in role can drain the gap, so warn: `--strict` still fails.
        CheckResult {
            name: "jobs_queue_coverage",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "declared fleet topology ({tier_count} tier(s){source}) leaves queue(s) {} drained by no \
                 [roles.<name>] preset; a tier that runs as a built-in role is not in this list",
                gap.join(", ")
            )),
            hint: Some(
                "Add the uncovered queue(s) to the pin of a [roles.<name>] preset, or set \
                 [jobs.fleet] tiers to list every tier, built-in roles included",
            ),
        }
    } else {
        CheckResult {
            name: "jobs_queue_coverage",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "declared fleet topology ({tier_count} tier(s){source}) leaves queue(s) {} drained by no \
                 worker tier; jobs enqueued to them will accumulate forever",
                gap.join(", ")
            )),
            hint: Some(
                "Add the uncovered queue(s) to a tier's jobs.pin in [jobs.fleet].tiers, or run an \
                 unpinned tier that drains everything",
            ),
        }
    }
}

pub(super) fn check_replica_migration_versions(
    primary_latest: Option<&str>,
    replica_latest: Option<&str>,
    fallback: DoctorReplicaFallback,
) -> CheckResult {
    match (primary_latest, replica_latest) {
        (Some(primary), Some(replica)) if primary == replica => CheckResult {
            name: "replica_migrations",
            status: CheckStatus::Pass,
            detail: Some(format!("replica replayed latest migration {primary}")),
            hint: None,
        },
        (Some(primary), Some(replica)) => {
            let detail = format!(
                "replica migration version {replica} is behind primary migration version {primary}"
            );
            match fallback {
                DoctorReplicaFallback::FailReadiness => CheckResult {
                    name: "replica_migrations",
                    status: CheckStatus::Fail,
                    detail: Some(detail),
                    hint: Some(
                        "Wait for the replica to replay the latest migration before admitting traffic",
                    ),
                },
                DoctorReplicaFallback::Primary => CheckResult {
                    name: "replica_migrations",
                    status: CheckStatus::Warn,
                    detail: Some(format!("{detail}; reads may fall back to primary")),
                    hint: Some(
                        "Restore replica replay or set replica_fallback = \"fail_readiness\" for stricter rollout gates",
                    ),
                },
            }
        }
        _ => CheckResult {
            name: "replica_migrations",
            status: CheckStatus::Warn,
            detail: Some("could not determine primary and replica migration versions".into()),
            hint: Some("Ensure both roles expose __diesel_schema_migrations"),
        },
    }
}

/// Whether a `sqlite://` target is a valid backend for the doctor's resolved
/// database topology, by **delegating to the real boot-time rule**
/// [`autumn_web::config::database_backend_consistency`] rather than re-deriving
/// it here.
///
/// `SQLite` is single-writer/single-host: it has no read-replica role, cannot be
/// horizontally sharded, and cannot be mixed with a Postgres role. So a
/// `sqlite://` URL only boots when it is the lone primary in a single-role,
/// single-backend config. Rather than mirror that rule (which drifted three
/// times — F19 missed the replica, F23 missed shards, F26 missed the legacy
/// `database.url`), this asks the exact function `DatabaseConfig::validate` uses:
/// doctor now agrees with boot for every role/backend mismatch (legacy `url`,
/// `primary_url`, `replica_url`, read replicas, shards, and anything added
/// later).
///
/// The effective primary backend is `primary_url` if set, else the legacy `url`
/// (mirroring `DatabaseConfig::effective_primary_url`). Returns `true` only when
/// the effective primary is `SQLite` *and* the real validation accepts the
/// topology; a non-`SQLite` primary returns `false` because this helper only gates
/// the `SQLite` Pass path (Postgres roles keep their TCP reachability checks).
pub(super) fn sqlite_primary_target_is_bootable(
    legacy_url: Option<&str>,
    primary_url: Option<&str>,
    replica_url: Option<&str>,
    has_shards: bool,
) -> bool {
    use autumn_web::config::{DatabaseBackend, database_backend_consistency};
    // Only gates the SQLite Pass: a non-SQLite effective primary is handled by
    // the ordinary host:port reachability path.
    if primary_url.or(legacy_url).and_then(DatabaseBackend::detect) != Some(DatabaseBackend::Sqlite)
    {
        return false;
    }
    // Bootable iff the real boot-time rule accepts every configured role.
    database_backend_consistency(legacy_url, primary_url, replica_url, has_shards).is_ok()
}

/// Finding F27: run the boot-time backend-consistency rule as an
/// **unconditional** doctor check, independent of which backend is the effective
/// primary.
///
/// `DatabaseConfig::validate` refuses to boot any config whose roles mix
/// backends: a `sqlite://` primary with a Postgres legacy `database.url` (F26), a
/// Postgres primary with a `sqlite://` legacy `database.url` (F27, the mirror
/// image), a `SQLite` read replica or shard, etc. The `SQLite`-only bootability
/// gate ([`sqlite_primary_target_is_bootable`]) only fires when the *effective
/// primary* is `SQLite`, so a Postgres-primary mismatch slipped through: with the
/// Postgres primary reachable, `autumn doctor --strict` could greenlight a config
/// the app rejects at boot because the legacy `SQLite` role was never validated.
///
/// This check asks the exact function boot uses on **every** resolved role, so
/// doctor Fails the same mismatched configs boot Fails, whatever the primary
/// backend. It is the authoritative signal: when it Fails, `run()` withholds the
/// per-role connectivity Pass so a reachable primary can't contradict it.
pub(super) fn check_database_backend_consistency(
    legacy_url: Option<&str>,
    primary_url: Option<&str>,
    replica_url: Option<&str>,
    has_shards: bool,
) -> CheckResult {
    match autumn_web::config::database_backend_consistency(
        legacy_url,
        primary_url,
        replica_url,
        has_shards,
    ) {
        Ok(()) => CheckResult {
            name: "db_backend_consistency",
            status: CheckStatus::Pass,
            detail: Some("all configured database roles use the same backend".to_owned()),
            hint: None,
        },
        Err(msg) => CheckResult {
            name: "db_backend_consistency",
            status: CheckStatus::Fail,
            detail: Some(msg),
            hint: Some(
                "Align every database role (database.url, primary_url, replica_url, shards) on a \
                 single backend — this is exactly what the app validates at boot",
            ),
        },
    }
}

/// Finding F28: a malformed `[[database.shards]]` entry (a missing `primary_url`
/// or `name`, a non-table entry, a duplicate shard name) is REJECTED by
/// [`crate::migrate::try_resolve_shard_database_urls_from_sources`] — the exact
/// resolver `autumn migrate` and the runtime config loader use — so it is a
/// boot-blocking problem, not "no shards".
///
/// Before F28, `run()` collapsed that `Err` to `has_shards = false`, so a
/// malformed shard entry on a `sqlite://` primary was treated as an unsharded
/// lone-primary config: the backend-consistency check Passed and the `SQLite`
/// primary still received the no-host connectivity Pass, letting `autumn doctor
/// --strict` greenlight a topology the app cannot boot. This turns the
/// resolver's rejection into an authoritative doctor Fail (like the F27
/// `backend_consistent` gate, `run()` also withholds the per-role connectivity
/// Pass when this fires) so doctor agrees with boot.
pub(super) fn check_shard_config_resolvable(resolver_error: &str) -> CheckResult {
    CheckResult {
        name: "db_shard_config",
        status: CheckStatus::Fail,
        detail: Some(format!(
            "[[database.shards]] is malformed — doctor cannot validate the database topology: \
             {resolver_error}"
        )),
        hint: Some(
            "Fix the [[database.shards]] entries so each has a string `name` and `primary_url` \
             with unique names — the app rejects the same config at boot",
        ),
    }
}

pub(super) fn check_db_role_connectivity(
    role: &'static str,
    database_url: &str,
    reachable: impl Fn(&str, u16) -> bool,
    sqlite_target_bootable: bool,
) -> CheckResult {
    // A `sqlite://` target names a local file (#1614), so TCP reachability does not apply. SQLite
    // is single-writer: `DatabaseConfig::validate` rejects it as a replica or in a mixed-backend
    // topology, so it passes only as the bootable lone primary.
    if autumn_web::config::DatabaseBackend::detect(database_url)
        == Some(autumn_web::config::DatabaseBackend::Sqlite)
    {
        if sqlite_target_bootable {
            return CheckResult {
                name: "db_connectivity",
                status: CheckStatus::Pass,
                detail: Some(format!(
                    "{role} database is a local SQLite target (no host:port to reach)"
                )),
                hint: None,
            };
        }
        return CheckResult {
            name: "db_connectivity",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "{role} database is a SQLite target, but SQLite is single-writer/single-host: \
                 read replicas and shards require the postgres backend, and every database role \
                 must use the same backend"
            )),
            hint: Some(
                "Use a single SQLite database (no replica_url), or switch every database role to \
                 postgres://",
            ),
        };
    }
    match parse_db_host_port(database_url) {
        None => CheckResult {
            name: "db_connectivity",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "cannot parse {role} database URL to extract host:port"
            )),
            hint: Some("Ensure database URLs in autumn.toml use postgres:// or postgresql://"),
        },
        Some((host, port)) if reachable(&host, port) => CheckResult {
            name: "db_connectivity",
            status: CheckStatus::Pass,
            detail: Some(format!("{role} database reachable at {host}:{port}")),
            hint: None,
        },
        Some((host, port)) => CheckResult {
            name: "db_connectivity",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "cannot connect to {role} database at {host}:{port}"
            )),
            hint: Some("Start Postgres and verify the configured database role URL"),
        },
    }
}

pub(super) fn check_db_connectivity(
    database_url: &str,
    sqlite_target_bootable: bool,
) -> CheckResult {
    check_db_role_connectivity(
        "primary",
        database_url,
        tcp_reachable,
        sqlite_target_bootable,
    )
}

pub(super) fn check_pending_migrations(database_url: &str) -> CheckResult {
    match std::process::Command::new("diesel")
        .args(["migration", "pending"])
        .env("DATABASE_URL", database_url)
        .output()
    {
        Err(_) => CheckResult {
            name: "pending_migrations",
            status: CheckStatus::Warn,
            detail: Some("diesel CLI not found; cannot check pending migrations".into()),
            hint: Some(crate::migrate::DIESEL_CLI_INSTALL_HINT),
        },
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let pending = stdout.lines().filter(|l| !l.trim().is_empty()).count();
            if pending == 0 {
                CheckResult {
                    name: "pending_migrations",
                    status: CheckStatus::Pass,
                    detail: Some("no pending migrations".into()),
                    hint: None,
                }
            } else {
                CheckResult {
                    name: "pending_migrations",
                    status: CheckStatus::Warn,
                    detail: Some(format!("{pending} pending migration(s)")),
                    hint: Some("Run `autumn migrate` to apply pending migrations"),
                }
            }
        }
        Ok(_) => CheckResult {
            name: "pending_migrations",
            status: CheckStatus::Warn,
            detail: Some("diesel migration pending returned non-zero".into()),
            hint: Some("Run `autumn migrate` to apply pending migrations"),
        },
    }
}

/// `SQLite`-target variant of the pending-migration probe (`SQLite` foundation,
/// issue #1614). [`check_pending_migrations`] shells out to `diesel migration
/// pending` and, when the diesel CLI is absent, points users at
/// `cargo install diesel_cli ... --features postgres` — a Postgres-specific
/// hint/`--strict` failure that doesn't apply to a `SQLite` app. `SQLite`
/// migration checks are not yet wired (tracked in #1906), so this is an honest
/// informational Pass with a deferred note rather than the Postgres diesel probe
/// or a silent claim that migrations are up to date.
pub(super) fn check_pending_migrations_sqlite() -> CheckResult {
    CheckResult {
        name: "pending_migrations",
        status: CheckStatus::Pass,
        detail: Some(
            "SQLite app: migration checks are not yet wired; skipping the Postgres diesel probe"
                .into(),
        ),
        hint: Some(
            "SQLite migration support is tracked in https://github.com/autumn-foundation/autumn/issues/1906",
        ),
    }
}

pub(super) fn check_replica_migrations(
    primary_url: &str,
    replica_url: &str,
    fallback: DoctorReplicaFallback,
) -> CheckResult {
    let primary_latest = latest_applied_migration_version(primary_url);
    let replica_latest = latest_applied_migration_version(replica_url);
    check_replica_migration_versions(
        primary_latest.as_deref(),
        replica_latest.as_deref(),
        fallback,
    )
}

pub(super) fn latest_applied_migration_version(database_url: &str) -> Option<String> {
    parse_latest_applied_migration_version(&diesel_migration_list(database_url)?)
}

/// The `diesel migration list` output for `database_url`, or `None` when the
/// binary is absent, the database is unreachable, or the command failed.
///
/// Best effort by design: every caller treats "nothing known" as "raise no
/// finding", which makes a missing `diesel` CLI impossible to mistake for a
/// clean database.
pub(super) fn diesel_migration_list(database_url: &str) -> Option<String> {
    let output = std::process::Command::new("diesel")
        .args(["migration", "list"])
        .env("DATABASE_URL", database_url)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) fn parse_latest_applied_migration_version(output: &str) -> Option<String> {
    parse_applied_migration_tokens(output)
        .max()
        .map(std::borrow::ToOwned::to_owned)
}

/// Parse (host, port) from a Postgres connection URL.
pub fn parse_db_host_port(url: &str) -> Option<(String, u16)> {
    // postgres://[user:pass@]host[:port]/db
    let without_scheme = url
        .strip_prefix("postgres://")
        .or_else(|| url.strip_prefix("postgresql://"))?;

    let authority = without_scheme.split('/').next()?;

    let host_port = authority
        .rfind('@')
        .map_or(authority, |at| &authority[at + 1..]);

    if let Some(rest) = host_port.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        let after_bracket = &rest[close + 1..];
        let port = if let Some(port) = after_bracket.strip_prefix(':') {
            port.parse().ok()?
        } else if after_bracket.is_empty() {
            5432
        } else {
            return None;
        };
        return Some((host.to_owned(), port));
    }

    match host_port.matches(':').count() {
        1 => {
            let (host, port) = host_port.split_once(':')?;
            Some((host.to_owned(), port.parse().ok()?))
        }
        _ => Some((host_port.to_owned(), 5432)),
    }
}

/// Resolve the configured HTTP port from `autumn.toml` (fallback: 3000).
pub(super) fn resolve_server_port() -> u16 {
    std::fs::read_to_string("autumn.toml")
        .ok()
        .and_then(|c| toml::from_str::<toml::Table>(&c).ok())
        .and_then(|t| {
            t.get("server")
                .and_then(|s| s.get("port"))
                .and_then(toml::Value::as_integer)
                .and_then(|p| u16::try_from(p).ok())
        })
        .unwrap_or(3000)
}
