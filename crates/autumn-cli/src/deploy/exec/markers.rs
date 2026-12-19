//! Proxy upstreams, snapshots and marker commands.

use super::super::ResolvedDeployConfig;

use super::ops::RemoteCommand;
use super::probe::ProxyServiceOptions;
use super::slots::{
    LAST_DEPLOY_DEPLOYED, live_slot_marker, previous_release_marker, proxy_options_marker,
    record_last_deploy_fragment,
};
use super::ssh::shell_quote;

/// The `host:port` loopback upstream string the proxy routes at.
pub(super) fn loopback_upstream(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

/// Per-deploy scratch path holding the pre-refresh kamal-proxy unit's content hash,
/// so [`ProxyController::refresh_installed_ops`]
/// can decide whether the unit ACTUALLY changed on this host (issue #2070). Keyed on
/// the unique `release_id` so two shared-host deploys never race on a fixed scratch
/// path; the restart step removes it.
///
/// [`ProxyController::refresh_installed_ops`]: super::super::proxy::ProxyController::refresh_installed_ops
pub(super) fn proxy_unit_snapshot_path(release_id: &str) -> String {
    format!("/tmp/autumn-kamal-proxy-unit-{release_id}.sha256")
}

/// Command that records which slot now serves live traffic AND the loopback
/// `port` its unit was rendered with, as `{slot}\t{port}` (read by the next
/// redeploy's [`probe_deploy_state`], and copied into the previous-release marker
/// by `record_previous_release` so a later rollback targets the real listener).
///
/// The port is persisted because it is `slot_app_port(current server.port, slot)`
/// computed AT THIS deploy — correct at deploy time even if a later deploy changes
/// `server.port`, which would make re-deriving it from the then-current config
/// wrong. Readers that only need the slot parse the FIRST field and tolerate the
/// older slot-only format.
///
/// [`probe_deploy_state`]: super::probe::probe_deploy_state
pub(super) fn record_live_slot(cfg: &ResolvedDeployConfig, slot: &str, port: u16) -> RemoteCommand {
    RemoteCommand::new(
        "record-live-slot",
        format!(
            "printf '%s\\t%s' {} {} > {}",
            shell_quote(slot),
            port,
            shell_quote(&live_slot_marker(cfg))
        ),
    )
}

/// Command that records the proxy `ServiceOptions` (TLS on/off + host) THIS deploy
/// registered with kamal-proxy into the `shared/proxy-options` marker (issue
/// #2074), so the NEXT redeploy's durability-refresh re-register can preserve the
/// old release's own TLS/host instead of stamping the new config's onto it.
///
/// Written atomically (mktemp + `mv -f` into the marker's own `shared/` dir, an
/// atomic same-filesystem rename), matching [`commit_markers_command`], so a
/// concurrent next-deploy probe never observes a half-written marker. The value is
/// [`ProxyServiceOptions::marker_value`] (`{tls}\t{host}`), shell-quoted whole so a
/// host with special chars can't break out of the command.
pub(super) fn record_proxy_options(
    cfg: &ResolvedDeployConfig,
    options: &ProxyServiceOptions,
) -> RemoteCommand {
    let shared = cfg.shared_dir();
    let tmpl = format!("{shared}/proxy-options.tmp.XXXXXX");
    RemoteCommand::new(
        "record-proxy-options",
        format!(
            "otmp=$(mktemp {tmpl}) && printf '%s' {value} > \"$otmp\" && mv -f \"$otmp\" {marker} \
             && {last_deploy}",
            tmpl = shell_quote(&tmpl),
            value = shell_quote(&options.marker_value()),
            marker = shell_quote(&proxy_options_marker(cfg)),
            // The last marker write on both forward paths, so this is where "this host completed a
            // deploy" becomes true. Advisory; see `record_last_deploy_fragment`.
            last_deploy = record_last_deploy_fragment(cfg, LAST_DEPLOY_DEPLOYED),
        ),
    )
}

/// Fallback slot + loopback port for the previous-release marker, used only when
/// the CURRENT live-slot marker is absent or predates the port field (older
/// slot-only format), so parsing never fails. In the normal path the real slot +
/// port are copied straight from the live-slot marker and these are ignored.
///
/// `slot` is the being-replaced release's live slot and `port`
/// (`= slot_app_port(current server.port, slot)`) its derived loopback port.
#[derive(Clone, Copy)]
pub(super) struct PrevMarkerFallback<'a> {
    pub(super) slot: &'a str,
    pub(super) port: u16,
}

/// Command that commits ALL post-flip on-disk state markers as ONE remote
/// transaction (#1938), shared verbatim by [`cutover_ops`] and [`rollback_ops`]
/// so the two paths can never drift.
///
/// Collapsing what used to be three separate SSH ops (record-previous,
/// link-current, record-live-slot) into a single `&&`-joined shell line removes
/// the multi-round-trip window in which a failure between the flip and completing
/// the markers could leave the proxy serving the new/rolled-back release while the
/// markers still described the old one (drift that then mis-picks the slot on the
/// next deploy). The combined op either lands as a unit or fails as a unit, and it
/// stays positioned strictly AFTER the `proxy-flip` op so the existing "post-flip
/// failure surfaces the raw error and runs NO teardown" fail-safe still holds.
///
/// The shell runs, in this exact order (order is load-bearing — the
/// previous-release marker must read `current` + live-slot BEFORE they change):
///   1. compute `prev` from `readlink current` + the CURRENT live-slot marker
///      (falling back to [`PrevMarkerFallback`] when the marker is absent/older),
///      and — only if `prev` is non-empty — write `{dir}\t{slot}\t{port}` to a
///      unique temp file in the shared dir and `mv` it onto `previous-release`;
///   2. `ln -sfn {release_dir} current` (already atomic);
///   3. write `{slot}\t{port}` to a unique temp file in the shared dir and `mv` it
///      onto `live-slot`.
///
/// Each individual marker file is updated via temp-file + `mv` (an atomic,
/// same-filesystem rename — the temp files are `mktemp`'d in the marker's own
/// `shared/` dir), never a truncating `>` redirect onto the live marker, so a
/// reader never observes a half-written marker. The marker FORMATS are unchanged
/// (`{slot}\t{port}` for live-slot, `{dir}\t{slot}\t{port}` for previous-release),
/// and the "only write previous-release when `prev` is non-empty" guard is
/// preserved.
///
/// `release_dir` is the release `current` is repointed to; `slot`/`port` are the
/// now-live slot and its loopback port (candidate on cutover, target on rollback).
///
/// [`cutover_ops`]: super::deploy_ops::cutover_ops
/// [`rollback_ops`]: super::rollback_ops::rollback_ops
pub(super) fn commit_markers_command(
    cfg: &ResolvedDeployConfig,
    release_dir: &str,
    slot: &str,
    port: u16,
    prev_fallback: PrevMarkerFallback<'_>,
    last_deploy_result: &str,
) -> RemoteCommand {
    let shared = cfg.shared_dir();
    let prev_tmpl = format!("{shared}/previous-release.tmp.XXXXXX");
    let live_tmpl = format!("{shared}/live-slot.tmp.XXXXXX");
    RemoteCommand::new(
        "commit-markers",
        format!(
            "prev=$(readlink {current} 2>/dev/null); \
             live=$(cat {live_marker} 2>/dev/null); \
             lslot=$(printf '%s' \"$live\" | cut -f1); \
             lport=$(printf '%s' \"$live\" | cut -s -f2); \
             [ -n \"$lslot\" ] || lslot={prev_slot}; \
             [ -n \"$lport\" ] || lport={prev_port}; \
             if [ -n \"$prev\" ]; then \
                 ptmp=$(mktemp {prev_tmpl}) && \
                 printf '%s\\t%s\\t%s' \"$prev\" \"$lslot\" \"$lport\" > \"$ptmp\" && \
                 mv -f \"$ptmp\" {prev_marker}; \
             fi && \
             ln -sfn {release_dir} {current} && \
             ltmp=$(mktemp {live_tmpl}) && \
             printf '%s\\t%s' {slot} {port} > \"$ltmp\" && \
             mv -f \"$ltmp\" {live_marker} && \
             {last_deploy}",
            // The last-deploy marker rides on the transaction that completes the cutover, which
            // redeploy and rollback share. It is advisory: its failure never turns a successful
            // commit into AmbiguousMarkers (see `record_last_deploy_fragment`).
            last_deploy = record_last_deploy_fragment(cfg, last_deploy_result),
            current = shell_quote(&cfg.current_symlink()),
            live_marker = shell_quote(&live_slot_marker(cfg)),
            prev_slot = shell_quote(prev_fallback.slot),
            prev_port = prev_fallback.port,
            prev_tmpl = shell_quote(&prev_tmpl),
            prev_marker = shell_quote(&previous_release_marker(cfg)),
            release_dir = shell_quote(release_dir),
            live_tmpl = shell_quote(&live_tmpl),
            slot = shell_quote(slot),
            port = port,
        ),
    )
}
