//! Blue/green slots, host markers and the last-deploy record.

use super::super::ResolvedDeployConfig;

use super::ssh::shell_quote;

/// The blue deploy slot.
pub const SLOT_BLUE: &str = "blue";
/// The green deploy slot.
pub const SLOT_GREEN: &str = "green";

/// The PRIVATE loopback port a slot's app release binds. The public port is owned
/// by the reverse proxy; blue takes `public + 1`, green `public + 2`, so the
/// candidate never collides with the proxy's public port or the live slot's port.
#[must_use]
pub fn slot_app_port(public_port: u16, slot: &str) -> u16 {
    let offset = if slot == SLOT_GREEN { 2 } else { 1 };
    public_port.saturating_add(offset)
}

/// The other slot (blue ↔ green).
#[must_use]
pub fn other_slot(slot: &str) -> &'static str {
    if slot == SLOT_BLUE {
        SLOT_GREEN
    } else {
        SLOT_BLUE
    }
}

/// Normalize an arbitrary slot string to one of the two known slots (defaulting
/// to blue) so a corrupt marker can never name a third slot.
pub(super) fn canonical_slot(slot: &str) -> &'static str {
    if slot.trim() == SLOT_GREEN {
        SLOT_GREEN
    } else {
        SLOT_BLUE
    }
}

/// systemd unit name for a slot's app release (without the `.service` suffix).
#[must_use]
pub fn slot_unit_name(service: &str, slot: &str) -> String {
    format!("{service}-{slot}")
}

/// `<unit>.service` as one shell word, for a remote `systemctl` line.
#[must_use]
pub fn unit_service_word(unit: &str) -> String {
    shell_quote(&format!("{unit}.service"))
}

/// Remote marker file recording which slot currently serves live traffic, so the
/// next redeploy can pick the OTHER slot for the candidate.
pub(super) fn live_slot_marker(cfg: &ResolvedDeployConfig) -> String {
    format!("{}/shared/live-slot", cfg.app_dir)
}

/// Remote marker file recording the PREVIOUS live release — its absolute dir, the
/// slot it runs on, and the loopback port it actually listens on, stored as
/// `{dir}\t{slot}\t{port}` (older markers omit the trailing port) — so a rollback
/// returns to the release `current` pointed at before the last promote, instead
/// of inferring it from release-dir mtimes (which is wrong after an
/// A→B→rollback→A→deploy-C history). Written whenever `current` is repointed to a
/// DIFFERENT release (redeploy cutover and rollback); cleared on a first deploy.
/// Mirrors [`live_slot_marker`]'s path convention (both live under `shared/`).
pub(super) fn previous_release_marker(cfg: &ResolvedDeployConfig) -> String {
    format!("{}/shared/previous-release", cfg.app_dir)
}

/// Remote marker file recording the proxy `ServiceOptions` (TLS on/off + host) the
/// LAST forward deploy registered with kamal-proxy, stored as `{tls}\t{host}`
/// (`1\tapp.example.com` for TLS-on, `0\t` for TLS-off/removed) — so the next
/// redeploy's durability-refresh re-register can PRESERVE the old release's own
/// TLS/host instead of stamping the new config's onto the still-live old release
/// (issue #2074). kamal-proxy exposes no `ServiceOptions` read-back, so this
/// host-side marker is the only way to recover what was actually registered.
/// Mirrors [`live_slot_marker`]'s path convention (both live under `shared/`).
pub(super) fn proxy_options_marker(cfg: &ResolvedDeployConfig) -> String {
    format!("{}/shared/proxy-options", cfg.app_dir)
}

/// Remote marker file recording the LAST state-changing deploy action this host
/// completed, stored as `{result}\t{utc-timestamp}` (issue #1621, AC-6).
///
/// AC-6 asks `deploy status` for the per-host *last deploy result*, and no other
/// on-host artefact answers it: `current`, `live-slot` and `previous-release` all
/// describe the release a host is serving, never how it got there. After a halted
/// rollout that compensated cleanly, every host reads back as healthy and
/// converged — which is exactly the state the operator wants distinguished from a
/// fleet that simply deployed.
///
/// **What it knows, precisely.** It is written by the ops that COMPLETE a cutover
/// ([`commit_markers_command`] and [`record_proxy_options`]), so it records the
/// last action that actually moved this host: [`LAST_DEPLOY_DEPLOYED`] or
/// [`LAST_DEPLOY_ROLLED_BACK`]. A deploy that fails BEFORE the cutover boundary
/// never reaches those ops (the host keeps serving its old release and is torn
/// down), so the marker still names the previous action — it is the host's last
/// completed action, not a verdict on the last rollout. `deploy status` says so
/// where it prints it.
///
/// Mirrors [`live_slot_marker`]'s path convention (all markers live under
/// `shared/`), so it survives cutovers and is pruned with nothing.
///
/// [`commit_markers_command`]: super::markers::commit_markers_command
/// [`record_proxy_options`]: super::markers::record_proxy_options
pub(super) fn last_deploy_marker(cfg: &ResolvedDeployConfig) -> String {
    format!("{}/shared/last-deploy", cfg.app_dir)
}

/// Marker word for a host that last completed a forward deploy (first deploy or
/// redeploy cutover). See [`last_deploy_marker`].
pub const LAST_DEPLOY_DEPLOYED: &str = "deployed";

/// Marker word for a host whose last completed action was a rollback — an
/// operator-invoked `autumn deploy rollback`, or the fleet driver compensating a
/// halted rollout (AC-3). See [`last_deploy_marker`].
pub const LAST_DEPLOY_ROLLED_BACK: &str = "rolled back";

/// Marker word for a host whose install was REMOVED again: a first deploy that was
/// torn down, either by its own pre-boundary failure or by the fleet driver
/// compensating a halted rollout (`CompensatedTeardown`). See
/// [`first_deploy_teardown_ops`] for why a teardown REWRITES this marker instead of
/// deleting it. See [`last_deploy_marker`].
///
/// [`first_deploy_teardown_ops`]: super::rollback_ops::first_deploy_teardown_ops
pub const LAST_DEPLOY_TORN_DOWN: &str = "torn down";

/// Shell fragment that records `result` into the [`last_deploy_marker`], written
/// atomically (mktemp + `mv -f`) like every other marker.
///
/// **Advisory by construction.** The fragment is a `{ … || true; }` group, so a
/// failure to write it can never fail the op it is appended to. That is
/// deliberate: it rides on `commit-markers` — whose failure is the one the fleet
/// driver refuses to auto-roll-back from, because a partially-applied marker
/// triple makes the rollback target unprovable — and a cosmetic status field must
/// not be able to push a host into that state.
pub(super) fn record_last_deploy_fragment(cfg: &ResolvedDeployConfig, result: &str) -> String {
    let shared = cfg.shared_dir();
    let tmpl = format!("{shared}/last-deploy.tmp.XXXXXX");
    format!(
        "{{ rtmp=$(mktemp {tmpl}) && printf '%s\\t%s' {result} \
         \"$(date -u +%Y-%m-%dT%H:%M:%SZ)\" > \"$rtmp\" && mv -f \"$rtmp\" {marker} || true; }}",
        tmpl = shell_quote(&tmpl),
        result = shell_quote(result),
        marker = shell_quote(&last_deploy_marker(cfg)),
    )
}

/// The last completed deploy action a host reports, parsed from the
/// [`last_deploy_marker`] (issue #1621, AC-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastDeploy {
    /// The recorded action word — [`LAST_DEPLOY_DEPLOYED`] or
    /// [`LAST_DEPLOY_ROLLED_BACK`]. Kept as the raw string so a marker written by
    /// a newer CLI is reported verbatim rather than degrading to "unknown".
    pub result: String,
    /// When it was recorded, as the host's UTC `date -u +%Y-%m-%dT%H:%M:%SZ`, or
    /// `None` for a marker written before the timestamp field existed.
    pub at: Option<String>,
}

/// Parse a [`last_deploy_marker`] body (`{result}\t{timestamp}`).
///
/// Degrades to `None` for an empty/whitespace-only body — a missing marker (a host
/// that has never completed a cutover) and an unreadable one are the same "we
/// cannot tell", never a fabricated result.
pub(super) fn parse_last_deploy(raw: &str) -> Option<LastDeploy> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (result, at) = raw.split_once('\t').unwrap_or((raw, ""));
    let result = result.trim();
    if result.is_empty() {
        return None;
    }
    Some(LastDeploy {
        result: result.to_owned(),
        at: Some(at.trim())
            .filter(|at| !at.is_empty())
            .map(ToOwned::to_owned),
    })
}

/// The resolved blue/green slot layout for a deploy.
///
/// The candidate always takes the slot the live release is NOT using, so both
/// releases run side by side across the cutover and the candidate never binds the
/// live port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotPlan {
    /// Public port fronted by the proxy (the app's configured `server.port`).
    pub public_port: u16,
    /// Slot the candidate release takes.
    pub candidate_slot: &'static str,
    /// Loopback port the candidate binds.
    pub candidate_port: u16,
    /// Slot the currently-live release uses (equals `candidate_slot` on a first
    /// deploy, where there is nothing to drain yet).
    pub live_slot: &'static str,
    /// Loopback port the currently-live release binds.
    pub live_port: u16,
}

impl SlotPlan {
    /// First deploy: the initial release takes the blue slot.
    #[must_use]
    pub fn first(public_port: u16) -> Self {
        Self {
            public_port,
            candidate_slot: SLOT_BLUE,
            candidate_port: slot_app_port(public_port, SLOT_BLUE),
            live_slot: SLOT_BLUE,
            live_port: slot_app_port(public_port, SLOT_BLUE),
        }
    }

    /// Redeploy: the candidate takes the slot the live release is NOT using.
    #[must_use]
    pub fn redeploy(public_port: u16, live_slot: &str) -> Self {
        let live_slot = canonical_slot(live_slot);
        let candidate_slot = other_slot(live_slot);
        Self {
            public_port,
            candidate_slot,
            candidate_port: slot_app_port(public_port, candidate_slot),
            live_slot,
            live_port: slot_app_port(public_port, live_slot),
        }
    }
}

/// Whether a cutover runs the pending-migration one-shot (issue #1621, AC-4).
///
/// A fleet's schema is **fleet-wide**, so a rollout migrates exactly once. A naive
/// per-host loop would run the `AUTUMN_MIGRATE=1` one-shot on every host: the
/// Postgres session advisory lock (`crates/autumn-web/src/migrate.rs`) keeps that *correct*,
/// but hosts 2..N each pay the lock wait and, far worse, a migration failing on
/// host 2 **after** host 1 has already cut over is precisely the mixed-version
/// fleet #1621 forbids. So the fleet driver schedules the migration on ONE host
/// and builds every other host's cutover with [`Self::Skip`].
///
/// The op stays **inside** [`cutover_ops`] rather than being hoisted into a fleet
/// pre-phase: in its historical position (between `start-candidate` and
/// `readiness-gate`) it sits PRE-boundary relative to `proxy-flip`, so a failed
/// migration keeps the entire existing, already-tested auto-rollback path for free
/// — [`execute_with_teardown`] runs `candidate_teardown_ops`, the old release keeps
/// serving, and the caller gets `CandidateRolledBack { failed_step: "migrate" }`.
/// A standalone pre-phase would have to re-implement candidate teardown from
/// scratch for zero gain.
///
/// This is an **enum, not a `bool`**, deliberately: Phase 2 of #1621 (role-based
/// rollout — a designated migrator host, worker roles) needs to express more than
/// yes/no and must not force a second signature break on [`cutover_ops`], the
/// most exact-vector-asserted builder in the deploy path.
///
/// [`first_deploy_ops`] takes the SAME parameter (issue #1607, AC-3): a first
/// deploy migrates too — its pending migrations run before the initial release
/// ever starts — so a fleet still runs exactly ONE migration whatever mix of
/// first deploys and redeploys it contains.
///
/// [`cutover_ops`]: super::deploy_ops::cutover_ops
/// [`execute_with_teardown`]: super::execute_teardown::execute_with_teardown
/// [`first_deploy_ops`]: super::deploy_ops::first_deploy_ops
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrateStep {
    /// Run the pending-migration one-shot before the flip — today's behavior, in
    /// today's exact position.
    Run,
    /// Omit ONLY the migrate op; every other step keeps its identity and relative
    /// position (the cutover boundary in particular). Used for every host in a
    /// fleet run except the one that carries the migration.
    Skip,
}
