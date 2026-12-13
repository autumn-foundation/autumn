//! Public port checks.

use super::exec;

/// Perform a real deploy (issue #1607, Slices 1–3).
///
/// Runs the same preflight as `check` and aborts before touching the server if
/// anything fails (AC-6). It then probes the target ([`exec::probe_deploy_state`])
/// to choose between:
///
/// - **first deploy** ([`exec::first_deploy_ops`]) — install the reverse proxy on
///   the public port and stand the initial release up on a private loopback slot
///   behind it, or
/// - **zero-downtime redeploy** ([`exec::cutover_ops`]) — stand the candidate up
///   on the idle slot, run migrations before cutover, gate on `/ready`, then have
///   the proxy flip live traffic to it and drain the old release (AC-2/AC-3).
///
/// Either path carries a [`exec::candidate_teardown_ops`] plan so a failure
/// before go-live auto-rolls-back the candidate (AC-4): a redeploy leaves the old
/// release serving ([`exec::execute_redeploy`]); a first deploy has no previous
/// release and fails loudly after tearing the candidate down
/// ([`exec::execute_first_deploy`]).
/// The HTTPS port kamal-proxy binds by default (and cannot disable). A
/// public/HTTP port — or a blue/green slot port derived from it — equal to this
/// collides with the always-bound HTTPS listener.
pub(super) const PROXY_HTTPS_PORT: u16 = 443;

/// Reject a deploy public/HTTP port that cannot work with the proxy topology.
///
/// One guard runs here, before any remote work, and it is **unconditional** (it
/// does not depend on whether TLS is enabled): kamal-proxy `run` binds its
/// `--https-port 443` listener by DEFAULT and that listener cannot be disabled,
/// and each blue/green slot binds a private loopback port derived from the
/// public port ([`exec::slot_app_port`]: blue = `public + 1`, green =
/// `public + 2`). If the proxy's HTTP port *or* either slot port lands on 443 it
/// collides with the always-bound HTTPS listener and the proxy can never start.
/// With blue/green at `+1`/`+2`, that rejects `public ∈ {441, 442, 443}`.
///
/// There is deliberately **no** TLS-gated port-80 requirement: per-app TLS is
/// provisioned by kamal-proxy on its always-bound 443 via `deploy --host --tls`
/// (TLS-ALPN-01, no port 80 needed), so enabling `[deploy.tls]` works on any
/// non-colliding public port — on both first deploy and redeploy — without a
/// proxy HTTP-port change.
pub(super) fn validate_public_port(public_port: u16) -> Result<(), String> {
    // No port (proxy HTTP or a blue/green slot) may land on 443. Derive the slot ports
    // with the deploy's own offsets rather than hardcoding {441, 442, 443}.
    let blue_port = exec::slot_app_port(public_port, exec::SLOT_BLUE);
    let green_port = exec::slot_app_port(public_port, exec::SLOT_GREEN);
    let collision = if public_port == PROXY_HTTPS_PORT {
        Some("the proxy's HTTP listener")
    } else if blue_port == PROXY_HTTPS_PORT {
        Some("the blue app slot")
    } else if green_port == PROXY_HTTPS_PORT {
        Some("the green app slot")
    } else {
        None
    };
    if let Some(which) = collision {
        return Err(format!(
            "deploy public/HTTP port {public_port} is invalid — {which} would land on \
             {PROXY_HTTPS_PORT}, which kamal-proxy reserves for its HTTPS listener \
             (blue/green app slots bind `public+1`/`public+2`); use 80 (the default) or \
             another port outside {}\u{2013}{PROXY_HTTPS_PORT}",
            PROXY_HTTPS_PORT - 2,
        ));
    }
    Ok(())
}

/// Detect a concurrent `server.port` change on the **redeploy** path, BEFORE any op
/// runs (issue #2073, Option C).
///
/// The reboot-durability upgrade (#2070) makes every redeploy refresh the shared
/// kamal-proxy unit and, when that unit changed, restart `kamal-proxy run` and
/// re-register the still-live upstream. Both the restart's public bind and the
/// re-register's DERIVED loopback target are correct ONLY when computed from the
/// port the live release was ACTUALLY deployed under — so a detected change must
/// resolve to a [`exec::PublicPortMove`] the caller threads through every op
/// (phases 1-3 run against `old_port`, never `new_port`) rather than a value that
/// silently drifts mid-cutover.
///
/// The comparison is sourced from the INSTALLED proxy unit's `--http-port` (captured
/// by [`exec::probe_deploy_state`]), which is the ground truth of what the running
/// proxy actually binds:
///
///   - [`exec::InstalledProxyPort::Absent`] → no installed unit, i.e. a first-deploy
///     shape (the durability refresh writes it fresh at the requested port).
///     Nothing to move → `Ok(None)`. (This branch only runs when `current` is a
///     symlink, so this is the rare shape where the proxy unit is missing but a
///     release symlink exists.)
///   - [`exec::InstalledProxyPort::Port`] equal to the requested port → unchanged
///     redeploy (the common durability-upgrade path) → `Ok(None)`.
///   - [`exec::InstalledProxyPort::Port`] DIFFERENT from the requested port →
///     `Ok(Some(PublicPortMove { old_port, new_port }))`.
///   - [`exec::InstalledProxyPort::Unreadable`] → the unit is present but its
///     `--http-port` couldn't be read/parsed, so we can't prove which port (if any)
///     needs moving → **fail closed** (refuse) rather than risk a mid-cutover bind
///     failure.
pub(super) fn resolve_public_port_move(
    installed: &exec::InstalledProxyPort,
    new_public_port: u16,
) -> Result<Option<exec::PublicPortMove>, String> {
    match installed {
        exec::InstalledProxyPort::Absent => Ok(None),
        exec::InstalledProxyPort::Port(current) if *current == new_public_port => Ok(None),
        exec::InstalledProxyPort::Port(old_port) => Ok(Some(exec::PublicPortMove {
            old_port: *old_port,
            new_port: new_public_port,
        })),
        exec::InstalledProxyPort::Unreadable => Err(format!(
            "Cannot verify the installed kamal-proxy's HTTP port before a redeploy \
             (its systemd unit is present but its `--http-port` could not be read), so \
             a concurrent server.port change (config requests {new_public_port}) cannot \
             be ruled out and is refused to avoid stranding public traffic mid-cutover. \
             Re-provision the host (or repair the kamal-proxy unit) and retry."
        )),
    }
}

/// Pre-flight refuse for an UNPROVABLE `shared/proxy-options` marker on the redeploy
/// path (issue #2074), mirroring [`resolve_public_port_move`]'s `Unreadable`
/// fail-closed arm.
///
/// The durability-refresh re-register (#2070/#2071) re-registers the still-live OLD
/// release; #2074 preserves that release's own TLS/host by reading them back from the
/// `shared/proxy-options` marker. When the marker is:
///
///   - [`exec::ProxyOptionsMarker::Options`] → the old options are known → preserve
///     them (no refuse);
///   - [`exec::ProxyOptionsMarker::Absent`] → a legacy host (or first deploy) that
///     never wrote the marker → **allowed**: proceed as legacy (re-register with the
///     new config and write the marker this deploy — see the redeploy arm). Refusing
///     here would block the FIRST redeploy of every pre-existing host, the deadlock
///     #2074 explicitly rejects;
///   - [`exec::ProxyOptionsMarker::Unreadable`] → the marker is present but its
///     `{tls}\t{host}` value couldn't be parsed, so the old options can't be proved →
///     **fail closed** (refuse): a concurrent `deploy.tls.host` change can't be safely
///     preserved across the one-time restart, and stamping the wrong host onto the
///     live release on a rollback is worse than refusing.
pub(super) fn refuse_unprovable_proxy_options(
    marker: &exec::ProxyOptionsMarker,
) -> Result<(), String> {
    match marker {
        exec::ProxyOptionsMarker::Absent | exec::ProxyOptionsMarker::Options(_) => Ok(()),
        exec::ProxyOptionsMarker::Unreadable => Err(
            "Cannot verify the last-deployed proxy TLS/host options before a redeploy \
             (the shared/proxy-options marker is present but unreadable), so a concurrent \
             deploy.tls.host change cannot be preserved across the one-time reboot-durability \
             restart and is refused to avoid stranding the live release behind the wrong \
             TLS/host on a rollback. Redeploy with deploy.tls unchanged to repair the marker, \
             then change the host in a separate deploy. Tracked in #2074."
                .to_owned(),
        ),
    }
}
