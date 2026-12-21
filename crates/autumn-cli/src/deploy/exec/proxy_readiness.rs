//! Proxy readiness and live-slot reconcile.

use super::super::ResolvedDeployConfig;
use super::super::proxy::ProxyController;

use super::error::DeployExecError;
use super::markers::record_live_slot;
use super::ops::DeployOp;
use super::release_dir::run_proxy_compat_probe;
use super::slots::{SLOT_BLUE, SLOT_GREEN, canonical_slot, slot_app_port};
use super::ssh::DeployExecutor;

/// Whether this deploy may PREPARE the target host by installing a missing proxy
/// binary (issue #1607, AC-1), or must leave the host untouched.
///
/// Resolved from `[deploy] install_proxy` (default `true`). The opt-out exists for
/// operators who provision the proxy themselves — a pinned corporate build, a
/// package they maintain, a host they do not want a container runtime on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyProvisioning {
    /// Install the proxy binary when — and only when — the host has none.
    Auto,
    /// Never install anything; a missing binary is an actionable failure.
    Disabled,
}

/// What the read-only proxy assessment found on the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyReadiness {
    /// A working proxy binary is installed (or the controller declares no probe):
    /// nothing to prepare.
    Ready,
    /// The host has no usable proxy binary, and this deploy may install one. The
    /// caller prepends [`ProxyController::binary_install_ops`] to that host's op
    /// vector — see [`assess_proxy_readiness`].
    NeedsInstall,
}

/// Decide, WITHOUT mutating the target, whether the host already has a working
/// reverse proxy or needs one installed (issue #1607, AC-1; the CLI-drift guard is
/// issue #2053).
///
/// AC-1 puts the target-host precondition at "at most a stock Ubuntu LTS with SSH
/// access", so a missing kamal-proxy is something this command fixes rather than
/// something it demands the operator fix first. This function only *decides*; the
/// fix itself is an ordinary op at the head of that host's sequence, which is what
/// keeps the fleet's all-hosts probe phase strictly read-only ("no host is touched
/// until every host is graded") and lets a failed install ride the same halt +
/// compensation path as any other pre-cutover failure.
///
/// The three cases:
///
/// - **Working binary** (or no probe declared) → [`ProxyReadiness::Ready`], silent,
///   nothing beyond the read-only probe ran. A host that is already fine is
///   untouched.
/// - **No usable binary**, host prep allowed and the controller can install one →
///   [`ProxyReadiness::NeedsInstall`].
/// - **A binary that responds but has drifted** (renamed/removed subcommand or
///   flag), or a missing binary this deploy may not or cannot fix → fail closed
///   with the controller's actionable message. A responding binary is NEVER
///   replaced: it is somebody's working install, possibly shared with another app
///   on the host.
///
/// # Errors
///
/// Returns [`DeployExecError::ProxyIncompatible`] when the installed proxy's CLI
/// surface has drifted, or when the host has no usable proxy and this deploy may
/// not install one (`[deploy] install_proxy = false`, or a controller that declares
/// no installer); or the executor's error if the probe cannot run.
pub fn assess_proxy_readiness(
    proxy: &impl ProxyController,
    exec: &impl DeployExecutor,
    provisioning: ProxyProvisioning,
) -> Result<ProxyReadiness, DeployExecError> {
    let Some(verdict) = run_proxy_compat_probe(proxy, exec)? else {
        return Ok(ProxyReadiness::Ready);
    };
    let Err(failure) = verdict else {
        return Ok(ProxyReadiness::Ready);
    };

    // Only an ABSENT binary is host prep's business, and only when this deploy is
    // allowed to prepare the host and the controller knows how.
    if !failure.binary_missing {
        // A responding binary whose CLI surface drifted: never ours to replace.
        return Err(DeployExecError::ProxyIncompatible {
            message: failure.message,
        });
    }
    match (provisioning, proxy.binary_install_ops()) {
        (ProxyProvisioning::Auto, Some(_)) => Ok(ProxyReadiness::NeedsInstall),
        // The host COULD have been prepared, but the operator declined it. Say which
        // setting is in force, so the message names the reason this deploy stopped
        // rather than describing the branch that is not running.
        (ProxyProvisioning::Disabled, _) => Err(DeployExecError::ProxyIncompatible {
            message: format!(
                "{} (`[deploy] install_proxy = false` declines host preparation, so this \
                 deploy will not install it for you)",
                failure.message,
            ),
        }),
        // The controller has no installer at all (it expects its binary to arrive
        // some other way): report the missing binary unchanged.
        (ProxyProvisioning::Auto, None) => Err(DeployExecError::ProxyIncompatible {
            message: failure.message,
        }),
    }
}

/// Map a live loopback port back to its slot using the public port: blue binds
/// `public + 1`, green `public + 2` ([`slot_app_port`]). Any other offset (or a
/// port below the public port) is not a recognized slot port → `None`.
pub(super) fn slot_for_port(public_port: u16, port: u16) -> Option<&'static str> {
    match port.checked_sub(public_port)? {
        1 => Some(SLOT_BLUE),
        2 => Some(SLOT_GREEN),
        _ => None,
    }
}

/// Parse the loopback port out of a `127.0.0.1:<port>` target field (optionally
/// scheme-prefixed, e.g. `http://127.0.0.1:3001`), else `None`.
///
/// Anchored to the EXACT loopback host [`loopback_upstream`] routes upstreams at,
/// so a stray `host:port` in some other `kamal-proxy list` column (a public host,
/// a timestamp) can never be mistaken for the app target. A non-empty alphanumeric
/// run immediately after the digits (e.g. `127.0.0.1:3001x`) is rejected rather
/// than partially parsed.
///
/// [`loopback_upstream`]: super::markers::loopback_upstream
pub(super) fn loopback_port(field: &str) -> Option<u16> {
    const HOST: &str = "127.0.0.1:";
    let start = field.find(HOST)? + HOST.len();
    let rest = &field[start..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    if rest[digits.len()..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    digits.parse().ok()
}

/// The single loopback target port `kamal-proxy list` UNAMBIGUOUSLY reports
/// serving `service_name`, or `None` when the signal is absent or unclear.
///
/// This is the proxy's OBSERVED current upstream target — the port the live slot
/// is ACTUALLY routed to right now — and is the ground truth of what is being
/// served, independent of the public port or any persisted marker (#2071). It is
/// returned ONLY when exactly one output row carries `service_name` as a standalone
/// whitespace field (the header row never does, and a service listed twice is
/// ambiguous → `None`) and that row carries exactly one distinct `127.0.0.1:<port>`
/// target. Deliberately does NOT require the port to map to a slot band under the
/// current public port: on a `server.port` change the live release still binds its
/// OLD port, which no longer maps to a slot relative to the NEW public port, yet is
/// exactly the port we must preserve.
#[must_use]
pub fn proxy_live_target_port(list_stdout: &str, service_name: &str) -> Option<u16> {
    let service = service_name.trim();
    if service.is_empty() {
        return None;
    }
    let mut rows = list_stdout
        .lines()
        .filter(|line| line.split_whitespace().any(|field| field == service));
    let row = rows.next()?;
    // The service is listed more than once → ambiguous, fall back.
    if rows.next().is_some() {
        return None;
    }
    // Collect the distinct loopback target port(s) named in the row.
    let mut port: Option<u16> = None;
    for field in row.split_whitespace() {
        if let Some(p) = loopback_port(field) {
            match port {
                None => port = Some(p),
                Some(existing) if existing == p => {}
                // Two DIFFERENT loopback ports in one row → ambiguous, fall back.
                Some(_) => return None,
            }
        }
    }
    port
}

/// The slot `kamal-proxy list` UNAMBIGUOUSLY reports serving `service_name`, or
/// `None` when the signal is absent or unclear (→ caller falls back to the marker).
///
/// A definite slot is returned ONLY when [`proxy_live_target_port`] resolves an
/// unambiguous single `127.0.0.1:<port>` target AND `port - public_port` maps to a
/// slot (1=blue, 2=green). Every other shape — service absent, no/garbled target,
/// two different target ports, a port mapping to neither slot — yields `None`.
pub(super) fn proxy_live_slot(
    list_stdout: &str,
    service_name: &str,
    public_port: u16,
) -> Option<&'static str> {
    slot_for_port(
        public_port,
        proxy_live_target_port(list_stdout, service_name)?,
    )
}

/// The decision from reconciling the live-slot marker against the live proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotReconcile {
    /// Slot to plan the redeploy from — the proxy-authoritative slot on an
    /// unambiguous disagreement, otherwise the marker's slot (unchanged behavior).
    pub live_slot: &'static str,
    /// Whether the on-host live-slot marker should be repaired to `live_slot`.
    /// `true` ONLY on an unambiguous proxy-vs-marker disagreement.
    pub repair: bool,
    /// A loud drift-warning line, present ONLY on genuine disagreement so drift
    /// stays observable; `None` on agreement or any fall-back.
    pub warn: Option<String>,
}

/// Decide the live slot for redeploy planning by reconciling the live-slot marker
/// (`marker_slot`) against `kamal-proxy list` output — a pure, fully testable
/// function (issue #1938 drift elimination).
///
/// The residual drift #1938 addresses: an interrupted post-flip marker write can
/// leave the `live-slot` marker naming the slot the proxy is NOT serving, so the
/// next redeploy would pick the already-live slot and restart it, interrupting the
/// live upstream. kamal-proxy knows the truth (its routed target), so:
///
/// - Proxy UNAMBIGUOUSLY names a slot that DIFFERS from the marker → treat the
///   proxy as authoritative: plan from the proxy slot (so the candidate takes the
///   genuinely-idle slot), flag `repair = true`, and return a loud `warn` naming
///   the disagreement (drift stays observable, not silently papered over).
/// - Proxy agrees, OR the proxy signal is absent/ambiguous/unparseable (list
///   failed, service unlisted or listed twice, target unparseable, port maps to
///   neither slot) → keep the marker's slot EXACTLY as today: no repair, no warn,
///   no planner change. A reconcile never changes a deploy on an unclear signal.
#[must_use]
pub fn reconcile_live_slot(
    marker_slot: &str,
    proxy_list_stdout: &str,
    service_name: &str,
    public_port: u16,
) -> SlotReconcile {
    let marker_slot = canonical_slot(marker_slot);
    match proxy_live_slot(proxy_list_stdout, service_name, public_port) {
        Some(proxy_slot) if proxy_slot != marker_slot => SlotReconcile {
            live_slot: proxy_slot,
            repair: true,
            warn: Some(format!(
                "deploy state drift: live-slot marker says {marker_slot} but \
                 kamal-proxy is serving {proxy_slot}; reconciling from proxy"
            )),
        },
        _ => SlotReconcile {
            live_slot: marker_slot,
            repair: false,
            warn: None,
        },
    }
}

/// Op that repairs a drifted live-slot marker to the proxy-authoritative slot.
///
/// Prepended to the redeploy sequence (before [`commit_markers_command`] reads
/// the marker) so the marker on disk is corrected as an early, atomic deploy op.
/// Reuses [`record_live_slot`]'s single marker-writer; the persisted port is
/// `slot_app_port(public_port, slot)`, which — since the reconcile only fires when
/// the proxy port already mapped to `slot` via `public_port` — equals the port the
/// proxy reported.
///
/// [`commit_markers_command`]: super::markers::commit_markers_command
#[must_use]
pub fn live_slot_marker_repair_op(
    cfg: &ResolvedDeployConfig,
    slot: &str,
    public_port: u16,
) -> DeployOp {
    let slot = canonical_slot(slot);
    let mut repair = record_live_slot(cfg, slot, slot_app_port(public_port, slot));
    repair.label = LIVE_SLOT_REPAIR_LABEL;
    DeployOp::Run(repair)
}

/// The label of [`live_slot_marker_repair_op`].
///
/// It is not `record-live-slot`, the label of the same marker write after
/// `migrate`: the repair always runs before `migrate`, and a failure there must
/// not read as a moved schema (#2276).
pub const LIVE_SLOT_REPAIR_LABEL: &str = "repair-live-slot";
