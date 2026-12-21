//! The deploy-state probe and proxy options.

use super::super::ResolvedDeployConfig;

use super::error::DeployExecError;
use super::ops::RemoteCommand;
use super::proxy_readiness::{SlotReconcile, reconcile_live_slot};
use super::slots::{SLOT_BLUE, canonical_slot, live_slot_marker, proxy_options_marker};
use super::ssh::{DeployExecutor, shell_quote};

/// Whether the target is a first deploy or a redeploy (and, if so, which slot is
/// currently live).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeployMode {
    /// No promoted `current` release yet — take the first-deploy path.
    First,
    /// A `current` release already exists — take the zero-downtime cutover path.
    Redeploy {
        /// Slot the currently-live release serves on.
        live_slot: &'static str,
    },
}

/// The proxy `ServiceOptions` (TLS on/off + host) a forward deploy registered
/// with kamal-proxy (issue #2074), recorded in the `shared/proxy-options` marker
/// so the next redeploy's durability-refresh re-register can PRESERVE the old
/// release's own TLS/host rather than stamp the new config's onto the still-live
/// old release. `host` is `Some` iff `tls` (kamal-proxy only carries a `--host`
/// when `--tls` is on); a removed host is representable as `{tls:false,host:None}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyServiceOptions {
    /// Whether the deploy registered TLS (`--host <host> --tls`).
    pub tls: bool,
    /// The TLS host, `Some` iff `tls` (empty/absent when TLS is off).
    pub host: Option<String>,
}

impl ProxyServiceOptions {
    /// Serialize to the `shared/proxy-options` marker value: `{tls}\t{host}`, with
    /// `tls` as `1`/`0` and `host` empty when TLS is off. Round-trips through
    /// [`parse_proxy_options`]. The single-string form (rather than two printf args)
    /// keeps the write DRY with the parser and the tests.
    #[must_use]
    pub(super) fn marker_value(&self) -> String {
        format!(
            "{}\t{}",
            if self.tls { "1" } else { "0" },
            self.host.as_deref().unwrap_or("")
        )
    }
}

/// The `shared/proxy-options` marker state captured in the deploy-start probe
/// round-trip (issue #2074), mirroring [`InstalledProxyPort`]. The redeploy path
/// uses it to decide the durability-refresh re-register's TLS/host:
///
/// - [`Self::Absent`] (no marker / a legacy host) → proceed as legacy: re-register
///   with the NEW config options and WRITE the marker this deploy (self-heals);
/// - [`Self::Options`] → PRESERVE these OLD options on the re-register of the
///   still-live old release (the candidate flip still uses the new config);
/// - [`Self::Unreadable`] (present but unparseable) → FAIL CLOSED (refuse) — the old
///   options can't be proved, so a concurrent host change can't be safely preserved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyOptionsMarker {
    /// No `shared/proxy-options` marker on disk (a first-deploy shape, or a
    /// pre-#2074 host that never wrote one). Treated as legacy — see the enum docs.
    Absent,
    /// The marker file is present but its `{tls}\t{host}` value could not be parsed
    /// (missing field, bad TLS token, or TLS-on with an empty host). The refuse
    /// guard FAILS CLOSED here — the old options can't be proved.
    Unreadable,
    /// The parsed options the last forward deploy registered.
    Options(ProxyServiceOptions),
}

/// Parse the probe's proxy-options section into a [`ProxyOptionsMarker`] (#2074).
///
/// The section is `cat shared/proxy-options` (empty when the file is absent). The
/// marker value is `{tls}\t{host}` (see [`ProxyServiceOptions::marker_value`]):
///
/// - empty (absent file, or an empty marker) → [`ProxyOptionsMarker::Absent`];
/// - `1\t<non-empty host>` → `Options{tls:true, host:Some(host)}`;
/// - `0\t` (host ignored) → `Options{tls:false, host:None}`;
/// - anything else — no tab (missing field), a non-`{0,1}` TLS token, or `1\t` with
///   an empty host → [`ProxyOptionsMarker::Unreadable`] (fail closed).
///
/// Only surrounding newlines are trimmed (NOT the tab), so a well-formed TLS-off
/// `0\t` is not mistaken for a fieldless `0`.
pub(super) fn parse_proxy_options(section: &str) -> ProxyOptionsMarker {
    let s = section.trim_matches(|c| c == '\n' || c == '\r');
    if s.is_empty() {
        return ProxyOptionsMarker::Absent;
    }
    // Exactly two tab fields; a missing tab (fieldless) can't be trusted → fail closed.
    let mut parts = s.splitn(2, '\t');
    let tls_field = parts.next().unwrap_or_default();
    let Some(host_field) = parts.next() else {
        return ProxyOptionsMarker::Unreadable;
    };
    match tls_field {
        "1" if !host_field.is_empty() => ProxyOptionsMarker::Options(ProxyServiceOptions {
            tls: true,
            host: Some(host_field.to_owned()),
        }),
        "0" => ProxyOptionsMarker::Options(ProxyServiceOptions {
            tls: false,
            host: None,
        }),
        // `1\t` with an empty host, a bad TLS token, or any other shape: unprovable.
        _ => ProxyOptionsMarker::Unreadable,
    }
}

/// The `--http-port` state of the currently-installed kamal-proxy systemd unit,
/// captured in the same deploy-start probe round-trip (#2073). The redeploy path
/// compares it against the requested `server.port` to detect a concurrent public-
/// port change BEFORE touching the proxy: the reboot-durability restart-refresh
/// (#2070) re-execs `kamal-proxy run` and re-registers the still-live upstream at
/// its DERIVED port, which is only correct when computed from the port the proxy
/// is ACTUALLY installed on. A detected change resolves to a [`PublicPortMove`]
/// (Option C) — the OLD port drives every op through the drain of the old release,
/// and the move to the NEW port is deferred to its own post-cutover phase
/// ([`execute_public_port_rebind`]).
///
/// [`execute_public_port_rebind`]: super::public_port_rebind::execute_public_port_rebind
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstalledProxyPort {
    /// No proxy unit file on disk (a first-deploy shape — the durability refresh
    /// writes it fresh). Nothing to compare against, so no move is detected.
    Absent,
    /// The unit file is present but its `run --http-port {N}` value could not be
    /// read/parsed (missing flag, non-numeric, out of range, or ambiguous). The
    /// redeploy path FAILS CLOSED here — a move can't be proven safe without
    /// knowing the actual installed port.
    Unreadable,
    /// The port the installed unit's `ExecStart … run --http-port {N}` binds.
    Port(u16),
}

/// A `server.port` change detected between the installed kamal-proxy unit and the
/// requested config, on the redeploy path (issue #2073, Option C).
///
/// Every op through the drain of the old release (phases 1-3: standing the
/// candidate up on the OLD port's non-colliding slot, the health-gated flip, and
/// draining the old release) runs as if `server.port` were still `old_port` — the
/// public port itself does not move until [`execute_public_port_rebind`]'s own,
/// separate failure boundary (phase 4), which rolls back to `old_port` on failure.
///
/// [`execute_public_port_rebind`]: super::public_port_rebind::execute_public_port_rebind
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicPortMove {
    /// The port the installed kamal-proxy unit actually binds right now.
    pub old_port: u16,
    /// The port the config requests.
    pub new_port: u16,
}

/// Delimiter appended by the deploy-start probe between the first-vs-redeploy
/// detection and the raw `kamal-proxy list` output, so both are captured in ONE
/// remote round-trip and split apart by the Rust side. Deliberately distinctive
/// so it can never collide with a marker/slot value.
pub(super) const PROXY_LIST_DELIM: &str = "---autumn-kamal-proxy-list---";

/// Delimiter appended after the `kamal-proxy list` section, before the installed
/// proxy unit's `--http-port` grep (#2073), so the three sections ride in ONE
/// round-trip. Its ABSENCE (older recorded output / a scripted test that stubs
/// only the mode) is treated as [`InstalledProxyPort::Absent`] — a conservative
/// "nothing to conflict with" so the refuse guard never fires on synthetic input.
pub(super) const PROXY_UNIT_DELIM: &str = "---autumn-kamal-proxy-unit---";

/// Sentinel the probe prints in the unit section when the proxy unit file does
/// NOT exist on disk — distinguishing [`InstalledProxyPort::Absent`] (no unit) from
/// [`InstalledProxyPort::Unreadable`] (unit present but no parseable `--http-port`).
pub(super) const NO_PROXY_UNIT_SENTINEL: &str = "---autumn-no-proxy-unit---";

/// Delimiter appended after the installed-unit `--http-port` grep, before the
/// `shared/proxy-options` marker `cat` (#2074), so all four sections ride in ONE
/// round-trip. Its ABSENCE (older recorded output / a scripted test) leaves an
/// empty options section → [`ProxyOptionsMarker::Absent`] (proceed as legacy — the
/// refuse guard never fires on synthetic input).
pub(super) const PROXY_OPTIONS_DELIM: &str = "---autumn-kamal-proxy-options---";

/// Delimiter appended after the `shared/proxy-options` marker, before the
/// checked `current` target (issue #1621, AC-6), so all five sections ride
/// in ONE round-trip. Its ABSENCE (a host deployed before this feature, older
/// recorded output, or a scripted test) leaves an empty section →
/// [`DeployProbe::current_release_dir`] `None` — "unknown", never a guessed id.
pub(super) const CURRENT_RELEASE_DELIM: &str = "---autumn-current-release---";

/// The release id encoded in a resolved `current` release dir: its basename
/// (issue #1621, AC-6).
///
/// `None` for an empty or root-only path, so an unreadable symlink can never be
/// mistaken for a release named `""` — the drift report treats an unknown release
/// as a DISTINCT reported state and never as drift, and that distinction depends on
/// this returning `None` rather than something empty-but-`Some`.
#[must_use]
pub fn release_id_from_dir(dir: &str) -> Option<&str> {
    let trimmed = dir.trim().trim_end_matches('/');
    let id = trimmed.rsplit('/').next().unwrap_or_default();
    (!id.is_empty()).then_some(id)
}

/// The outcome of the deploy-start probe: the first-vs-redeploy [`DeployMode`],
/// the raw `kamal-proxy list` output, AND the installed proxy unit's `--http-port`
/// state — all captured in the SAME remote round-trip, so a drifted live-slot
/// marker can be reconciled against the live proxy and a concurrent `server.port`
/// change detected, both without a second probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployProbe {
    /// First-vs-redeploy decision (parsed exactly as before from the marker).
    pub mode: DeployMode,
    /// Raw `kamal-proxy list` stdout (empty when the proxy could not be listed —
    /// the reconcile then falls back to the marker, fail-safe).
    pub proxy_list: String,
    /// The installed kamal-proxy unit's `--http-port` (#2073), used by the redeploy
    /// path to detect a concurrent `server.port` change before touching the proxy
    /// and resolve it to a [`PublicPortMove`].
    pub installed_proxy_port: InstalledProxyPort,
    /// The proxy TLS/host options the last forward deploy recorded (#2074), used by
    /// the redeploy path to PRESERVE the old release's options on the durability
    /// re-register — or FAIL CLOSED when the marker is present but unreadable.
    pub last_proxy_options: ProxyOptionsMarker,
    /// The release dir the host's `current` symlink resolves to (#1621, AC-6); its
    /// basename is the deployed release id ([`release_id_from_dir`]).
    ///
    /// `None` if the symlink is absent or dangling, if its target is not a
    /// directory directly in `releases/` (#2277), or if the probe output has no
    /// such section. `None` means "unknown". The CLI never guesses the release.
    /// Only `deploy status` reads it.
    pub current_release_dir: Option<String>,
}

impl DeployProbe {
    /// The live-slot decision for this host, reconciled against the running proxy —
    /// pure, and `None` for a host with no promoted release at all.
    ///
    /// The ONE seam every fleet surface decides "which slot, and therefore which
    /// unit, is live" through: `deploy status` READS the maintenance flag off it and
    /// the `deploy maintenance` fan-out WRITES to it (review round 3). Sharing it is
    /// what stops the read path and the write path from disagreeing about which file
    /// matters — a `current` symlink can name a different release than the unit the
    /// proxy is actually serving (a flip that landed with a `commit-markers` that
    /// did not), and only the unit's own view is true for the running app.
    #[must_use]
    pub fn reconcile(&self, cfg: &ResolvedDeployConfig, public_port: u16) -> Option<SlotReconcile> {
        match &self.mode {
            DeployMode::First => None,
            DeployMode::Redeploy { live_slot } => Some(reconcile_live_slot(
                live_slot,
                &self.proxy_list,
                &cfg.service_name,
                public_port,
            )),
        }
    }
}

/// Parse the probe's unit section into an [`InstalledProxyPort`] (#2073).
///
/// The section is the stdout the probe shell prints between [`PROXY_UNIT_DELIM`]
/// and end-of-output:
///
/// - exactly the [`NO_PROXY_UNIT_SENTINEL`] → [`InstalledProxyPort::Absent`] (the
///   `[ -f … ]` test failed: no unit file);
/// - a single `--http-port {N}` line with an in-range `u16` → [`InstalledProxyPort::Port`];
/// - anything else — empty (unit present but `grep` matched nothing), multiple
///   matches, or a non-`u16` number → [`InstalledProxyPort::Unreadable`] (fail closed).
pub(super) fn parse_installed_proxy_port(section: &str) -> InstalledProxyPort {
    let trimmed = section.trim();
    if trimmed == NO_PROXY_UNIT_SENTINEL {
        return InstalledProxyPort::Absent;
    }
    // The unit exists, but only exactly one `--http-port {N}` match names the bound port; none or
    // several fail closed.
    let mut lines = trimmed.lines().map(str::trim).filter(|l| !l.is_empty());
    let (Some(single), None) = (lines.next(), lines.next()) else {
        return InstalledProxyPort::Unreadable;
    };
    // `single` is like `--http-port 80`; take the trailing integer.
    single
        .rsplit_once(char::is_whitespace)
        .and_then(|(_, n)| n.trim().parse::<u16>().ok())
        .map_or(InstalledProxyPort::Unreadable, InstalledProxyPort::Port)
}

/// The full deploy-start probe: first-vs-redeploy mode AND the raw `kamal-proxy
/// list` output, captured in a SINGLE remote round-trip.
///
/// The probe shell keeps the existing `current`/`live-slot` detection byte-for-
/// byte (its meaning is unchanged), then appends a delimited section running
/// `env -u XDG_RUNTIME_DIR kamal-proxy list` best-effort (`|| true`, stderr
/// suppressed) so a missing binary, dead control socket, or unlisted service can
/// never fail the probe. The `env -u XDG_RUNTIME_DIR` control-socket pin mirrors
/// `deploy_shell` (issue #1948 item 4): without it the SSH session's `pam_systemd`
/// `XDG_RUNTIME_DIR=/run/user/0` points the CLI at a different socket than the
/// supervised `kamal-proxy run` service (which has no `XDG_RUNTIME_DIR` → `/tmp`),
/// so on a real pam host the list would silently come back empty — disabling both
/// the #1938 drift reconcile and the observed-port path.
/// The mode section is split off on [`PROXY_LIST_DELIM`]; the remainder is split on
/// [`PROXY_UNIT_DELIM`] into the proxy list and the installed-unit section, which is
/// itself split on [`PROXY_OPTIONS_DELIM`] into the `--http-port` grep and the
/// `shared/proxy-options` marker `cat` (#2074). When a delimiter is absent (older
/// recorded output / a scripted test) that trailing section is empty and the probe
/// degrades safely — an empty proxy list (reconcile falls back to the marker),
/// [`InstalledProxyPort::Absent`], and [`ProxyOptionsMarker::Absent`] (each treated
/// as "nothing to conflict with" / "proceed as legacy").
///
/// # Errors
///
/// Returns the executor's error if the probe command cannot run.
pub fn probe_deploy_state(
    cfg: &ResolvedDeployConfig,
    exec: &impl DeployExecutor,
) -> Result<DeployProbe, DeployExecError> {
    // The last section prints `current`'s target only if it is a directory directly in `releases/`.
    // GNU `readlink -f` also resolves a dangling link (#2277), so the shell checks the result.
    let shell = format!(
        "if [ -L {current} ]; then printf 'redeploy:'; cat {marker} 2>/dev/null || printf '{blue}'; \
         else printf 'first'; fi; \
         printf '\\n{delim}\\n'; \
         env -u XDG_RUNTIME_DIR kamal-proxy list 2>/dev/null || true; \
         printf '\\n{unit_delim}\\n'; \
         if [ -f {unit} ]; then grep -hoE -e '--http-port[[:space:]]+[0-9]+' {unit} 2>/dev/null || true; \
         else printf '%s' '{no_unit}'; fi; \
         printf '\\n{opts_delim}\\n'; \
         cat {opts_marker} 2>/dev/null || true; \
         printf '\\n{current_delim}\\n'; \
         d=$(readlink -f {current} 2>/dev/null) && r=$(readlink -f {releases} 2>/dev/null) \
         && [ -d \"$d\" ] && [ \"${{d%/*}}\" = \"$r\" ] && printf '%s' \"$d\" || true",
        current = shell_quote(&cfg.current_symlink()),
        releases = shell_quote(&cfg.releases_dir()),
        marker = shell_quote(&live_slot_marker(cfg)),
        blue = SLOT_BLUE,
        delim = PROXY_LIST_DELIM,
        unit_delim = PROXY_UNIT_DELIM,
        unit = shell_quote(super::super::proxy::KAMAL_PROXY_UNIT_PATH),
        no_unit = NO_PROXY_UNIT_SENTINEL,
        opts_delim = PROXY_OPTIONS_DELIM,
        opts_marker = shell_quote(&proxy_options_marker(cfg)),
        current_delim = CURRENT_RELEASE_DELIM,
    );
    let out = exec.run(&RemoteCommand::new("detect-current", shell))?;
    let (mode_part, rest) = out
        .stdout
        .split_once(PROXY_LIST_DELIM)
        .unwrap_or((out.stdout.as_str(), ""));
    // A missing unit delimiter (older or scripted output) leaves the unit and options sections
    // empty: both read `Absent` and the deploy proceeds as legacy, never a spurious refusal.
    let (proxy_list, installed_proxy_port, last_proxy_options, current_release_dir) =
        match rest.split_once(PROXY_UNIT_DELIM) {
            Some((list, after_unit)) => {
                // Split the unit section into the `--http-port` grep and the proxy-options marker;
                // a missing delimiter reads as `Absent`.
                let (unit_section, after_opts) = after_unit
                    .split_once(PROXY_OPTIONS_DELIM)
                    .unwrap_or((after_unit, ""));
                // Then split off the checked `current` target (#1621). A missing delimiter (older
                // host, scripted test) yields `None`: release unknown, never a guessed id.
                let (opts_section, current_section) = after_opts
                    .split_once(CURRENT_RELEASE_DELIM)
                    .unwrap_or((after_opts, ""));
                (
                    list,
                    parse_installed_proxy_port(unit_section),
                    parse_proxy_options(opts_section),
                    parse_current_release(current_section),
                )
            }
            None => (
                rest,
                InstalledProxyPort::Absent,
                ProxyOptionsMarker::Absent,
                None,
            ),
        };
    let mode = mode_part
        .trim()
        .strip_prefix("redeploy:")
        .map_or(DeployMode::First, |marker| {
            // The marker is `{slot}\t{port}` (older ones are slot-only). Only the slot is read: the
            // cutover re-register uses the port derived from the effective public port (#2073),
            // which always equals the live port.
            let live_slot = canonical_slot(marker.split('\t').next().unwrap_or(SLOT_BLUE));
            DeployMode::Redeploy { live_slot }
        });
    Ok(DeployProbe {
        mode,
        proxy_list: proxy_list.to_owned(),
        installed_proxy_port,
        last_proxy_options,
        current_release_dir,
    })
}

/// Parse the probe's checked `current` target section (#1621, AC-6).
///
/// Empty (no release dir behind `current`, see [`probe_deploy_state`], or a
/// probe capture predating this section) → `None`. Anything else is the resolved release DIR, trimmed of surrounding
/// whitespace/newlines. Deliberately NOT fail-closed: this section is read-only
/// reporting, and refusing to report a status because a symlink is unreadable would
/// make `deploy status` useless on exactly the drifted host it exists to surface.
pub(super) fn parse_current_release(section: &str) -> Option<String> {
    let trimmed = section.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
