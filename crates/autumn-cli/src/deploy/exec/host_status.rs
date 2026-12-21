//! Maintenance and host status probes.

use super::super::ResolvedDeployConfig;

use super::error::DeployExecError;
use super::ops::RemoteCommand;
use super::probe::{DeployProbe, probe_deploy_state};
use super::proxy_readiness::SlotReconcile;
use super::slots::{
    LastDeploy, SLOT_BLUE, last_deploy_marker, parse_last_deploy, slot_app_port, slot_unit_name,
};
use super::ssh::{DeployExecutor, shell_quote};

/// Delimiter separating the two facts only `deploy status` needs — the live slot's
/// `/ready` HTTP code and the maintenance-flag presence — in one round-trip
/// (issue #1621, AC-6).
pub(super) const HOST_STATUS_DELIM: &str = "---autumn-host-status---";

/// Sentinel the status probe prints when a maintenance flag file exists.
pub(super) const MAINTENANCE_ON_SENTINEL: &str = "maintenance-on";

/// Whether a host is in maintenance, **as the unit it is actually running sees
/// it** (issue #1621, review round 1).
///
/// Deliberately three-valued rather than a `bool`. The flag file the runtime polls
/// is chosen by `AUTUMN_MAINTENANCE_FLAG_FILE` (see
/// [`autumn_web::maintenance::flag_file_path_from`]), which slot units only carry
/// from #1621 onwards — so on a host whose unit predates this feature the app polls
/// a release-local path the fleet switch does not own. Reading one fixed path and
/// calling the answer `on`/`off` therefore lies in both directions: `off` for a
/// host that is maintained, and `ON` for a host still taking traffic. When the CLI
/// cannot prove WHICH file the running unit polls it says so instead of guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceStatus {
    /// The file the running unit polls exists: the app is serving maintenance.
    On,
    /// The file the running unit polls does not exist: the app is serving traffic.
    Off,
    /// The live slot unit could not be read, so the file the app polls is unknown.
    /// **Fails closed** — never rendered as a confident `ON`/`off`.
    Unknown,
}

/// Which maintenance flag file the host's live slot unit resolves to (issue #1621,
/// review round 1).
///
/// Reported alongside [`MaintenanceStatus`] because it is the actionable half: a
/// host that does not poll the shared path will have its flag orphaned by the next
/// cutover, and a fleet-wide `deploy maintenance on` cannot reach it reliably.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceFlagSource {
    /// The unit declares `AUTUMN_MAINTENANCE_FLAG_FILE` and it is exactly the
    /// per-app shared path this CLI manages — the #1621 shape.
    Shared,
    /// The unit resolves to some OTHER file: no override at all (a pre-#1621 unit,
    /// polling `WorkingDirectory`-relative `tmp/autumn-maintenance.json`), or an
    /// override pointing somewhere this CLI does not write.
    Unshared,
    /// The unit could not be read, so nothing about the flag path is proved.
    Unknown,
}

/// The maintenance flag file the app on one slot ACTUALLY polls, resolved on the
/// host from that slot's unit (issue #1621, review round 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMaintenanceFlag {
    /// The path the unit makes the runtime poll: its `AUTUMN_MAINTENANCE_FLAG_FILE`
    /// when non-blank, else its `WorkingDirectory` joined with the cwd-relative
    /// legacy path — the same rule
    /// [`autumn_web::maintenance::flag_file_path_from`] applies at runtime.
    pub path: String,
    /// Whether that file existed at probe time.
    pub present: bool,
}

/// Shell that resolves, ON THE HOST, the maintenance flag file `live_slot`'s unit
/// makes the app poll — and whether it exists (issue #1621, review round 3).
///
/// The single copy of that rule. `deploy status` embeds it in its batched status
/// round-trip to REPORT the flag, and the `deploy maintenance` fan-out runs it via
/// [`probe_live_maintenance_flag`] to decide where to WRITE; a second copy is
/// exactly how the two would drift back apart into reporting one file and writing
/// another.
///
/// Prints nothing at all when the unit cannot be read — the caller's fail-closed
/// signal, never a fallback to a path the running app may not poll.
pub(super) fn live_maintenance_flag_shell(cfg: &ResolvedDeployConfig, live_slot: &str) -> String {
    format!(
        "if [ -f {unit} ]; then \
         autumn_mf=$(sed -n 's|^Environment={flag_env}=||p' {unit} 2>/dev/null | tail -n 1); \
         autumn_wd=$(sed -n 's|^WorkingDirectory=||p' {unit} 2>/dev/null | tail -n 1); \
         if [ -z \"$autumn_mf\" ] && [ -n \"$autumn_wd\" ]; then \
         autumn_mf=\"$autumn_wd/{legacy_rel}\"; fi; \
         if [ -n \"$autumn_mf\" ]; then printf '%s\\n' \"$autumn_mf\"; \
         if [ -f \"$autumn_mf\" ]; then printf '%s' '{on}'; fi; fi; fi",
        unit = shell_quote(&format!(
            "/etc/systemd/system/{}.service",
            slot_unit_name(&cfg.service_name, live_slot)
        )),
        flag_env = autumn_web::maintenance::MAINTENANCE_FLAG_FILE_ENV,
        legacy_rel = autumn_web::maintenance::MAINTENANCE_FLAG_FILE,
        on = MAINTENANCE_ON_SENTINEL,
    )
}

/// Parse what [`live_maintenance_flag_shell`] printed: `{path}\n[{sentinel}]`.
///
/// `None` — a blank or absent path — means the unit could not be read. It is
/// deliberately NOT degraded to the shared path: the whole point is that a
/// pre-#1621 unit polls somewhere else entirely.
pub(super) fn parse_live_maintenance_flag(section: &str) -> Option<LiveMaintenanceFlag> {
    let mut lines = section.trim_start_matches('\n').lines();
    let path = lines.next().unwrap_or_default().trim();
    if path.is_empty() {
        return None;
    }
    Some(LiveMaintenanceFlag {
        path: path.to_owned(),
        present: lines
            .next()
            .is_some_and(|line| line.trim() == MAINTENANCE_ON_SENTINEL),
    })
}

/// Resolve the maintenance flag file the host's live slot unit polls, in ONE
/// read-only round-trip (issue #1621, review round 3).
///
/// `Ok(None)` is the fail-closed answer — the unit is absent or unreadable, so
/// nothing about the running app's flag path is proved and the caller must not act
/// as though it were.
///
/// # Errors
///
/// Returns the executor's error only when the probe command cannot run at all.
pub fn probe_live_maintenance_flag(
    cfg: &ResolvedDeployConfig,
    live_slot: &str,
    exec: &impl DeployExecutor,
) -> Result<Option<LiveMaintenanceFlag>, DeployExecError> {
    let out = exec.run(&RemoteCommand::new(
        "detect-maintenance-flag",
        live_maintenance_flag_shell(cfg, live_slot),
    ))?;
    Ok(parse_live_maintenance_flag(&out.stdout))
}

/// Everything `autumn deploy status` reads from ONE host (issue #1621, AC-6).
///
/// Deliberately a superset of [`DeployProbe`] rather than an extension of it:
/// `deploy up` must NOT pay for a `curl` and a flag-file `test` on every host, and
/// the fields below are meaningless to a rollout. Keeping them here is what lets
/// [`probe_deploy_state`] stay exactly as costly as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostStatusProbe {
    /// The shared deploy-state probe: mode + live-slot marker, `kamal-proxy list`,
    /// the installed proxy port, the proxy-options marker and the `current` release.
    pub deploy: DeployProbe,
    /// HTTP status the live slot's loopback `/ready` answered with, or `None` when
    /// nothing answered (connection refused, no `curl`, a timeout, an
    /// unparseable code). `None` is "we could not tell", never "unhealthy".
    pub ready_code: Option<u16>,
    /// Whether the SHARED maintenance flag file exists on this host.
    ///
    /// Read from `{app_dir}/shared/…` — the release-independent path the #1621 slot
    /// units point `AUTUMN_MAINTENANCE_FLAG_FILE` at — so the answer survives a
    /// cutover, which is the whole reason that override exists. It is the state of
    /// ONE file, not a verdict: see [`Self::maintenance`] for what the RUNNING unit
    /// observes.
    pub shared_maintenance_flag: bool,
    /// Maintenance as the host's live slot unit actually observes it — the fact
    /// `deploy status` reports (issue #1621, review round 1).
    pub maintenance: MaintenanceStatus,
    /// Which file that verdict came from.
    pub maintenance_flag_source: MaintenanceFlagSource,
    /// The last state-changing deploy action this host COMPLETED, from the
    /// `shared/last-deploy` marker (AC-6), or `None` when the marker is absent or
    /// unreadable.
    ///
    /// See [`last_deploy_marker`] for exactly what it does and does not know: a
    /// deploy that failed before the cutover boundary never rewrites it, so it is
    /// the host's last completed action rather than a verdict on the last rollout.
    pub last_deploy: Option<LastDeploy>,
}

impl HostStatusProbe {
    /// The live-slot decision for this host, reconciled against the running proxy —
    /// pure, and `None` for a host with no promoted release at all.
    ///
    /// Shared with the rollout path's slot selection ([`reconcile_live_slot`]) and
    /// with the `deploy maintenance` fan-out through [`DeployProbe::reconcile`], so
    /// `status` reports the same slot a deploy would plan from — and the same one
    /// maintenance writes to — including the same proxy-over-marker precedence on a
    /// disagreement.
    ///
    /// [`reconcile_live_slot`]: super::proxy_readiness::reconcile_live_slot
    #[must_use]
    pub fn reconcile(&self, cfg: &ResolvedDeployConfig, public_port: u16) -> Option<SlotReconcile> {
        self.deploy.reconcile(cfg, public_port)
    }
}

/// The read-only status probe: the shared deploy-state round-trip PLUS the live
/// slot's `/ready` code and the maintenance-flag presence (issue #1621, AC-6).
///
/// Used ONLY by `deploy status`, never by `up` — see [`HostStatusProbe`]. Both
/// commands it runs are read-only (`readlink`/`cat`/`grep`, then `curl` and
/// `[ -f ]`), so this can be pointed at a production fleet mid-incident.
///
/// The readiness probe hits the LIVE slot's loopback port (the same
/// `http://127.0.0.1:{slot_port}/ready` the deploy's readiness gate polls), not the
/// public port: the public port is kamal-proxy's, and asking the proxy would report
/// the proxy's health rather than the release's. It is bounded by `--max-time` so a
/// hung app cannot stall a fleet-wide status, and its failure is never fatal —
/// `deploy status` must report the whole fleet or it is useless during the incident
/// it exists for.
///
/// # Errors
///
/// Returns the executor's error only when a probe command cannot run at all — the
/// caller renders that host as unreachable rather than aborting the fleet report.
pub fn probe_host_status(
    cfg: &ResolvedDeployConfig,
    public_port: u16,
    exec: &impl DeployExecutor,
) -> Result<HostStatusProbe, DeployExecError> {
    let deploy = probe_deploy_state(cfg, exec)?;
    // Poll whichever slot the proxy is actually serving; on a host with nothing
    // promoted yet, blue is the slot a first deploy takes, and the probe simply
    // reports that nothing answered.
    let live_slot = deploy
        .reconcile(cfg, public_port)
        .map_or(SLOT_BLUE, |reconcile| reconcile.live_slot);
    let shared_flag = cfg.maintenance_flag_file();
    let shell = format!(
        "curl -o /dev/null -s -m 5 -w '%{{http_code}}' http://127.0.0.1:{port}/ready 2>/dev/null \
         || true; \
         printf '\\n{delim}\\n'; \
         if [ -f {flag} ]; then printf '%s' '{on}'; fi; \
         printf '\\n{delim}\\n'; \
         cat {last_deploy} 2>/dev/null || true; \
         printf '\\n{delim}\\n'; \
         {unit_flag}",
        port = slot_app_port(public_port, live_slot),
        delim = HOST_STATUS_DELIM,
        flag = shell_quote(&shared_flag),
        on = MAINTENANCE_ON_SENTINEL,
        // The last completed deploy action, folded into this round-trip: `deploy status` runs
        // fleet-wide mid-incident, and every extra round-trip is paid per host.
        last_deploy = shell_quote(&last_deploy_marker(cfg)),
        // Resolve, on the host, the flag file the live slot unit makes the app poll. Reading the
        // unit rather than `current` stays correct for units rendered before #1621, which have no
        // override line. Shared with the `deploy maintenance` write path.
        unit_flag = live_maintenance_flag_shell(cfg, live_slot),
    );
    let out = exec.run(&RemoteCommand::new("probe-host-status", shell))?;
    // Tolerate missing sections: an older probe shape reports no last-deploy section, and a capture
    // without the unit section leaves the maintenance verdict `Unknown`.
    let mut sections = out.stdout.split(HOST_STATUS_DELIM);
    let ready_section = sections.next().unwrap_or_default();
    let shared_flag_section = sections.next().unwrap_or_default();
    let last_deploy_section = sections.next().unwrap_or_default();
    let unit_flag_section = sections.next().unwrap_or_default();
    // The unit section is `{resolved path}\n[{sentinel}]`. A blank/absent path is
    // "the unit could not be read" — fail closed rather than fall back to the
    // shared path, whose state the running unit may well not observe.
    let (maintenance, maintenance_flag_source) =
        match parse_live_maintenance_flag(unit_flag_section) {
            None => (MaintenanceStatus::Unknown, MaintenanceFlagSource::Unknown),
            Some(flag) => (
                if flag.present {
                    MaintenanceStatus::On
                } else {
                    MaintenanceStatus::Off
                },
                if flag.path == shared_flag {
                    MaintenanceFlagSource::Shared
                } else {
                    MaintenanceFlagSource::Unshared
                },
            ),
        };
    Ok(HostStatusProbe {
        deploy,
        // `curl` writes `000` when it never got a response; that is "nothing
        // answered", not an HTTP status, so it degrades to `None` like every other
        // unreadable capture.
        ready_code: ready_section
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|code| *code > 0),
        shared_maintenance_flag: shared_flag_section.trim() == MAINTENANCE_ON_SENTINEL,
        maintenance,
        maintenance_flag_source,
        last_deploy: parse_last_deploy(last_deploy_section),
    })
}
