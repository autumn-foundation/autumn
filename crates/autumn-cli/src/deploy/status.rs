//! `deploy status`.

use super::alerts::emit_drift_alert;
use super::db_target::StatusPort;
use super::resolved::{ResolvedDeployConfig, ssh_executor};
use super::resolved_fleet::ResolvedFleet;
use super::types::{DeployError, DeployOptions};
use super::{exec, fleet};

// ── `deploy status` (#1621) ──────────────────────────────────────────────────

/// Probe every fleet host read-only and collect its status row (issue #1621).
///
/// Serial and deterministic (declaration order), like every other fleet loop here:
/// threading the probes would put a `Sync` bound on `DeployExecutor` that the
/// `RefCell`-based test fake cannot satisfy, and status output must come out in
/// rollout order anyway. Parallelism is a later, isolated optimisation.
///
/// A host whose probe fails becomes an `unreachable` ROW, never an abort:
/// `deploy status` exists for incidents, and an incident is exactly when a host
/// may not answer. Only an executor-construction failure (a config with no SSH
/// target at all) aborts, because then NO host could be probed.
pub(super) fn collect_fleet_status<E, F>(
    fleet: &ResolvedFleet,
    public_port: u16,
    make_executor: F,
) -> Result<Vec<fleet::HostStatus>, DeployError>
where
    E: exec::DeployExecutor,
    F: Fn(&ResolvedDeployConfig) -> Result<E, DeployError>,
{
    let mut statuses = Vec::with_capacity(fleet.hosts.len());
    for cfg in &fleet.hosts {
        let executor = make_executor(cfg)?;
        // The probe error is deliberately not printed: it can carry remote stderr,
        // and "unreachable" in the table is the operator-facing fact.
        let status = exec::probe_host_status(cfg, public_port, &executor).map_or_else(
            |_| fleet::HostStatus::unreachable(cfg.host.clone().unwrap_or_default()),
            |probe| fleet::HostStatus::from_probe(cfg, public_port, &probe),
        );
        statuses.push(status);
    }
    Ok(statuses)
}

/// The stable `deploy status --json` shape (issue #1621, AC-6).
///
/// The repo's skills are a first-class consumer, so the field set is a documented
/// contract:
///
/// - `hosts`: one object per host, in `[deploy] hosts` (rollout) order, with
///   `host` (string), `reachable` (bool), `mode`
///   (`"deployed"`/`"not deployed"`/`"unknown"`/`"unreachable"`), `release`
///   (string or null when unknown), `live_slot` (string or null), `ready` (HTTP
///   status number or null), `maintenance` (`true`/`false` as the host's RUNNING
///   slot unit observes it, or `null` when the CLI could not prove which flag file
///   that unit polls — see `fleet::DRIFT_MAINTENANCE_UNPROVEN`), `proxy_port`
///   (number or null),
///   `last_deploy` (AC-6's third fact: `{result, at}` — `result` is `"deployed"`,
///   `"rolled back"` or `"torn down"` (a first deploy the driver compensated away,
///   so the host serves nothing), `at` the host's UTC timestamp or null — and the
///   whole object is null when the host has never completed a cutover or the marker
///   could not be read), and `drift` (array of reason strings, empty when none).
///   `last_deploy` is the host's own last COMPLETED action, not a verdict on the
///   last rollout: a deploy that failed before cutover never rewrites it (see
///   `fleet::LAST_DEPLOY_SCOPE_NOTE`).
/// - `version_drift` (bool), `state_drift` (array of `{host, reason}`), and
///   `drifted` (bool — the `--strict` condition).
///
/// Everything here is a host name, an enum word, a number, or a `&'static str`
/// reason — never a shell line, a remote capture, or a driver error, so no secret
/// can reach it.
pub(super) fn fleet_status_json(
    statuses: &[fleet::HostStatus],
    report: &fleet::DriftReport,
) -> serde_json::Value {
    let hosts: Vec<serde_json::Value> = statuses
        .iter()
        .map(|status| {
            let mode = if status.reachable {
                match status.mode {
                    Some(fleet::HostMode::First) => "not deployed",
                    Some(fleet::HostMode::Redeploy) => "deployed",
                    None => "unknown",
                }
            } else {
                "unreachable"
            };
            serde_json::json!({
                "host": status.host,
                "reachable": status.reachable,
                "mode": mode,
                "release": match &status.release {
                    fleet::ReleaseId::Known(id) => serde_json::Value::String(id.clone()),
                    fleet::ReleaseId::Unknown => serde_json::Value::Null,
                },
                "live_slot": status.live_slot,
                "ready": status.ready_code,
                // Three-valued: `true`/`false` are proved states of the file the running
                // slot unit polls, and `null` means unproved. Null stays falsy, so a
                // consumer testing `maintenance == true` never widens.
                "maintenance": match status.maintenance {
                    exec::MaintenanceStatus::On => serde_json::Value::Bool(true),
                    exec::MaintenanceStatus::Off => serde_json::Value::Bool(false),
                    exec::MaintenanceStatus::Unknown => serde_json::Value::Null,
                },
                "proxy_port": match status.installed_proxy_port {
                    exec::InstalledProxyPort::Port(port) => {
                        serde_json::Value::Number(port.into())
                    }
                    _ => serde_json::Value::Null,
                },
                "last_deploy": status.last_deploy.as_ref().map_or(
                    serde_json::Value::Null,
                    |last| serde_json::json!({ "result": last.result, "at": last.at }),
                ),
                "drift": report
                    .state_drift
                    .iter()
                    .filter(|(host, _)| *host == status.host)
                    .map(|(_, reason)| *reason)
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::json!({
        "hosts": hosts,
        "version_drift": report.version_drift,
        "state_drift": report
            .state_drift
            .iter()
            .map(|(host, reason)| serde_json::json!({ "host": host, "reason": reason }))
            .collect::<Vec<_>>(),
        "drifted": report.drifted(),
    })
}

/// `autumn deploy status`: probe every host read-only and render the shared
/// per-host table (or `--json`), exiting non-zero on drift only under `--strict`
/// (issue #1621, AC-6).
/// Say out loud that the public port was resolved WITHOUT validating the app
/// config, and what this command does about it (issue #1621, review round 1).
///
/// Never silent, and never on stdout: a `--json` consumer keeps the documented
/// shape while a human still sees WHY the port was resolved the hard way and WHICH
/// port the command is working against. `continues` is the caller's own second
/// line, because `status` (read-only) and `maintenance` (which uses the port only
/// to identify the live slot unit) owe the operator different sentences.
pub(super) fn warn_degraded_port(port: &StatusPort, profile: &str, continues: &str) {
    let Some(reason) = &port.degraded else {
        return;
    };
    eprintln!(
        "\u{26A0}\u{FE0F}  this project's configuration does not validate under the \
         `{profile}` deploy profile: {reason}"
    );
    eprintln!("{continues}\n");
}

pub(super) fn run_status(
    port: &StatusPort,
    app_name: &str,
    profile: &str,
    fleet: &ResolvedFleet,
    options: &DeployOptions,
) -> Result<(), DeployError> {
    if !options.json {
        eprintln!("\u{1F342} autumn deploy status\n");
    }
    warn_degraded_port(
        port,
        profile,
        &format!(
            "   `deploy status` is read-only, so it continues against the DECLARED \
             `[server] port = {}` for that profile (read without validation). \
             `autumn deploy check`/`up` still refuse to run until the config is fixed.",
            port.port
        ),
    );
    let statuses = collect_fleet_status(fleet, port.port, ssh_executor)?;
    let report = fleet::fleet_drift(&statuses);
    if options.json {
        // Reports (like `plan`) go to stdout; a `Value` cannot fail to serialise.
        println!(
            "{}",
            serde_json::to_string_pretty(&fleet_status_json(&statuses, &report))
                .expect("a serde_json::Value always serializes")
        );
    } else {
        for line in fleet::fleet_status_lines(&statuses, &report) {
            println!("{line}");
        }
    }
    if options.strict && report.drifted() {
        // Alert on drift only under `--strict` (#2267): an interactive `deploy status` must
        // not page anyone.
        emit_drift_alert(&report, app_name, profile);
        return Err(DeployError::DriftDetected);
    }
    Ok(())
}
