//! `deploy maintenance on|off` fan-out.

use super::db_target::StatusPort;
use super::resolved::ResolvedDeployConfig;
use super::resolved_fleet::ResolvedFleet;
use super::status::warn_degraded_port;
use super::types::{DeployAction, DeployError, MaintenanceOnArgs};
use super::{exec, fleet};

// ── `deploy maintenance on|off` fan-out (#1621) ──────────────────────────────

/// Serialize the maintenance flag body from the CLI flags (issue #1621).
///
/// Goes through `autumn_web::maintenance::MaintenanceConfig` — the exact struct
/// the RUNTIME deserializes — and the same pretty-printed JSON
/// `MaintenanceState::save_to_file` writes locally, so the fleet fan-out and the
/// local `autumn maintenance on` can never disagree about the wire format.
pub(super) fn maintenance_flag_body(args: &MaintenanceOnArgs) -> String {
    let config = autumn_web::maintenance::MaintenanceConfig {
        message: args.message.clone(),
        allow_ips: args.allow_ips.clone(),
        readonly: args.readonly,
        bypass_header: args.bypass_header.clone(),
    };
    serde_json::to_string_pretty(&config).expect("MaintenanceConfig always serializes")
}

/// Fan `maintenance on|off` out over every fleet host (issue #1621, AC-5).
///
/// **Best-effort-and-aggregate — deliberately the OPPOSITE of the rollout
/// driver** (plan §6.2). Rollout halts and compensates because a mixed-version
/// fleet is the harm; a control-plane switch that succeeded on 2 of 3 hosts must
/// NOT be rolled back (that pushes users back into the live window the operator is
/// closing) and must NOT stop at the failure (the remaining hosts are still
/// serving). Every host is attempted, every outcome is named in the table, and the
/// command exits non-zero when ANY host failed.
///
/// Per amendment A2 each `on` writes up to two flag paths, shared one FIRST:
///
/// - `{app_dir}/shared/autumn-maintenance.json` — the authoritative path the
///   #1621 slot units point `AUTUMN_MAINTENANCE_FLAG_FILE` at; survives cutovers.
///   Always written first, so a #1621 unit reacts within its 500 ms poll even if
///   the second write fails.
/// - the file the host's **live slot unit** actually makes the app poll, when that
///   is a DIFFERENT file — a unit deployed before #1621 carries no override and
///   polls its own `WorkingDirectory`-relative `tmp/autumn-maintenance.json`.
///   Resolved from the proxy-selected live slot's unit, exactly as `deploy status`
///   resolves the flag it REPORTS (review round 3); never from the `current`
///   symlink, which can name a different release than the unit that is running.
///
/// `off` removes the same set (`rm -f`, absent files are not an error).
///
/// `public_port` is what maps the proxy's routed target back to a slot, so it is
/// resolved exactly as `deploy status` resolves it — degraded fallback included,
/// because a maintenance window gets closed mid-incident and an unrelated invalid
/// setting must not stand in the way.
///
/// The executor factory is injected (generic, never `dyn`, no `Send`/`Sync`
/// bound) so the whole loop is unit-testable against one scripted fake per host.
pub(super) fn run_fleet_maintenance_with<E, F>(
    fleet: &ResolvedFleet,
    port: &StatusPort,
    profile: &str,
    action: DeployAction,
    args: Option<&MaintenanceOnArgs>,
    make_executor: F,
) -> Result<(), DeployError>
where
    E: exec::DeployExecutor,
    F: Fn(&ResolvedDeployConfig) -> Result<E, DeployError>,
{
    let on = matches!(action, DeployAction::MaintenanceOn);
    let verb = if on { "on" } else { "off" };
    eprintln!("\u{1F342} autumn deploy maintenance {verb}\n");
    warn_degraded_port(
        port,
        profile,
        &format!(
            "   `deploy maintenance` continues against the DECLARED `[server] port = {}` \
             for that profile (read without validation); it uses that port only to identify \
             which slot unit each host is running. `autumn deploy check`/`up` still refuse \
             to run until the config is fixed.",
            port.port
        ),
    );

    let total = fleet.hosts.len();
    // One executor per host, built up front: a host with no SSH target is a config error
    // caught before any host is half-changed.
    let executors = fleet
        .hosts
        .iter()
        .map(&make_executor)
        .collect::<Result<Vec<E>, DeployError>>()?;
    let names: Vec<String> = fleet
        .hosts
        .iter()
        .map(|cfg| cfg.host.clone().unwrap_or_default())
        .collect();

    let default_args = MaintenanceOnArgs::default();
    let body = maintenance_flag_body(args.unwrap_or(&default_args));

    let mut outcomes = Vec::with_capacity(total);
    for (index, cfg) in fleet.hosts.iter().enumerate() {
        eprintln!(
            "[{}/{total} {}] maintenance {verb}\u{2026}",
            index + 1,
            names[index],
        );
        outcomes.push(maintenance_one_host(
            cfg,
            port.port,
            on,
            &body,
            &executors[index],
        ));
        eprintln!();
    }

    for line in fleet::fleet_maintenance_summary_lines(&names, &outcomes, on) {
        eprintln!("{line}");
    }

    let failed = outcomes.iter().filter(|outcome| outcome.failed()).count();
    if failed > 0 {
        return Err(DeployError::FleetMaintenanceFailed {
            verb: if on { "on" } else { "off" },
            failed,
            total,
        });
    }
    Ok(())
}

/// What the write path could prove about the file this host's RUNNING unit polls
/// (issue #1621, review round 3).
pub(super) enum LiveFlagTarget {
    /// Nothing is promoted on this host, so no unit is serving and the shared write
    /// is the whole job.
    NoRelease,
    /// The live slot's unit resolves to exactly this file.
    Path(String),
    /// A release IS live, but its unit could not be read — so which file the
    /// application polls is NOT proved. Fail closed: never guessed from `current`.
    Unproved,
}

/// Apply `maintenance on|off` to ONE host, returning what happened — never an
/// error, because the caller continues past a failure (issue #1621, §6.2).
///
/// Two read-only probes first: `detect-current` (the same shared probe `up` runs)
/// for the live-slot decision, then `detect-maintenance-flag` — the SAME on-host
/// resolution `deploy status` reads the maintenance verdict with
/// ([`exec::probe_live_maintenance_flag`]) — for the file that slot's unit actually
/// makes the app poll. Resolving the write target the way the read path resolves
/// its answer is the point: the `current` symlink and the running unit disagree
/// whenever a proxy flip landed and `commit-markers` did not, and a flag written
/// under `current` is then a file nothing polls (review round 3).
///
/// Then the writes/removals per amendment A2, shared path FIRST.
///
/// Only op LABELS ever leave this function — the raw error can carry remote
/// stderr, and the aggregate report must not.
pub(super) fn maintenance_one_host<E: exec::DeployExecutor>(
    cfg: &ResolvedDeployConfig,
    public_port: u16,
    on: bool,
    body: &str,
    executor: &E,
) -> fleet::MaintenanceOutcome {
    let Ok(probe) = exec::probe_deploy_state(cfg, executor) else {
        return fleet::MaintenanceOutcome::Failed {
            failed_step: "detect-current",
        };
    };
    let target = match probe.reconcile(cfg, public_port) {
        None => LiveFlagTarget::NoRelease,
        // An unreadable unit or a failed probe proves nothing. The shared write still runs
        // below, but the host is reported as only partially changed.
        Some(reconcile) => {
            match exec::probe_live_maintenance_flag(cfg, reconcile.live_slot, executor) {
                Ok(Some(flag)) => LiveFlagTarget::Path(flag.path),
                Ok(None) | Err(_) => LiveFlagTarget::Unproved,
            }
        }
    };

    let shared = cfg.maintenance_flag_file();
    // The file the live unit polls, only when it is not the shared one: a unit from #1621 on
    // polls the shared path, and a second copy nothing reads would be litter.
    let live_path = match &target {
        LiveFlagTarget::Path(path) if *path != shared => Some(path.clone()),
        _ => None,
    };

    let mut ops: Vec<exec::DeployOp> = Vec::new();
    // The index the shared write lands at: a failure at or before it means the
    // host was NOT changed (fail closed); a failure after it means the shared
    // flag landed but the running unit's own file did not.
    let shared_index = if on {
        // Shared (authoritative) flag first: a unit from #1621 on reacts within 500 ms of this
        // write, so the window starts closing even if a later write fails.
        //
        // A never-deployed host has no `shared/` dir yet (`prepare-dirs` creates it), and scp
        // does not create parents, so mkdir -p ahead of the write (#2280).
        if let Some(parent) = remote_parent_dir(&shared) {
            ops.push(exec::DeployOp::Run(exec::RemoteCommand::new(
                "maintenance-prepare-shared-flag-dir",
                format!("mkdir -p {}", exec::shell_quote(parent)),
            )));
        }
        let shared_index = ops.len();
        ops.push(exec::DeployOp::WriteFile {
            label: "maintenance-write-shared",
            contents: exec::FileContents::Plain(body.to_owned()),
            remote_path: shared,
            // 0600, also on the local staging copy: the body can carry the `--bypass-header`
            // credential and the `--allow-ips` list. The slot unit reads it as the same
            // `cfg.user` that writes it, so 0600 suffices.
            mode: Some(0o600),
        });
        if let Some(path) = &live_path {
            // A pre-#1621 unit's flag dir (`tmp/` under its `WorkingDirectory`) exists only once
            // the runtime writes a flag, so mkdir -p first.
            if let Some(parent) = remote_parent_dir(path) {
                ops.push(exec::DeployOp::Run(exec::RemoteCommand::new(
                    "maintenance-prepare-live-flag-dir",
                    format!("mkdir -p {}", exec::shell_quote(parent)),
                )));
            }
            ops.push(exec::DeployOp::WriteFile {
                label: "maintenance-write-live-flag",
                contents: exec::FileContents::Plain(body.to_owned()),
                remote_path: path.clone(),
                // 0600 for the same reason as the shared write above.
                mode: Some(0o600),
            });
        }
        shared_index
    } else {
        // One `rm -f` for both paths: at least one is normally absent, which must not fail
        // the `off`, and `rm -f` needs no parent dir.
        let mut paths = exec::shell_quote(&shared);
        if let Some(path) = &live_path {
            paths.push(' ');
            paths.push_str(&exec::shell_quote(path));
        }
        let shared_index = ops.len();
        ops.push(exec::DeployOp::Run(exec::RemoteCommand::new(
            "maintenance-clear",
            format!("rm -f {paths}"),
        )));
        shared_index
    };

    for (index, op) in ops.iter().enumerate() {
        if exec::run_ops(std::slice::from_ref(op), executor).is_err() {
            // Name the step from the op: an upload failure carries no label. A failure at or
            // before the shared write leaves the host unchanged; a later one means the shared
            // flag landed but the running unit's own file did not.
            let failed_step = op.label();
            return if index <= shared_index {
                fleet::MaintenanceOutcome::Failed { failed_step }
            } else {
                fleet::MaintenanceOutcome::LiveUnitUnchanged { failed_step }
            };
        }
    }
    match target {
        LiveFlagTarget::NoRelease => fleet::MaintenanceOutcome::AppliedSharedOnly,
        LiveFlagTarget::Path(_) => fleet::MaintenanceOutcome::Applied,
        // Fail closed: a pre-#1621 unit ignores the shared flag, so a host whose live flag file
        // was not proved is not reported as changed.
        LiveFlagTarget::Unproved => fleet::MaintenanceOutcome::LiveUnitUnchanged {
            failed_step: "detect-maintenance-flag",
        },
    }
}

/// The parent directory of a remote absolute path, or `None` when it has none.
pub(super) fn remote_parent_dir(path: &str) -> Option<&str> {
    let (parent, _) = path.rsplit_once('/')?;
    (!parent.is_empty()).then_some(parent)
}
