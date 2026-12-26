//! `deploy up` and its host probe.

use super::proxy::ProxyController;
use autumn_web::config::AutumnConfig;
use std::path::Path;

use super::db_target::with_sqlite_data_contract;
use super::fleet_refusals::writable_db_is_sqlite;
use super::host_config::check_host_config;
use super::output::build_env_file;
use super::preflight_run::{collect_rollout_preflight, refuse_if_preflight_failed};
use super::public_port::{
    refuse_unprovable_proxy_options, resolve_public_port_move, validate_public_port,
};
use super::release_files::{
    default_release_id, locate_manifest_uploads, manifest_preflight_notice, resolve_release_binary,
};
use super::resolved::{ResolvedDeployConfig, ssh_executor};
use super::resolved_fleet::{PreflightCheck, ResolvedFleet, is_single_host_deploy};
use super::types::{DeployError, DeployOptions};
use super::up_with::run_up_with;
use super::{bake, exec, fleet, media, proxy};

/// Perform a real deploy of the whole configured fleet (issue #1607, Slices 1–3;
/// issue #1621).
///
/// Runs the same preflight as `check` — for EVERY configured host — and aborts
/// before touching any server if anything fails (AC-6/AC-7). It then mints ONE
/// release id for the whole run, probes every host read-only, plans the rollout,
/// and replaces the hosts ONE AT A TIME in `[deploy] hosts` order.
///
/// A single-host config is a one-host fleet: same ops, same output, same errors as
/// before #1621. The prologue here is the part that is fleet-wide by nature
/// (preflight, release id, release binary, env file, manifests, port validation);
/// everything host-shaped lives in [`run_up_with`], which takes those results as
/// data so the rollout loop is unit-testable against per-host fakes with no host,
/// no filesystem and no clock.
pub(super) fn run_up(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
    hosts: &[String],
    configured_host_count: usize,
    media_cfg: &media::MediaMtxHostConfig,
    ffmpeg_bin: &str,
    options: &DeployOptions,
) -> Result<(), DeployError> {
    eprintln!("\u{1F342} autumn deploy up\n");

    // Attach the SQLite data-file contract (#1909) before building the fleet, so every
    // host links the same path.
    let resolved = &with_sqlite_data_contract(resolved, config);

    let fleet = ResolvedFleet::from_targets(resolved, hosts);

    // Grade every host before any remote call, so an unreachable host 3 is reported
    // before host 1 is touched.
    let mut checks = collect_rollout_preflight(config, &fleet, configured_host_count);
    let env_file = build_env_file(config, resolved);
    // Ship the config manifest so the app does not boot on built-in defaults (#1952). The
    // same bytes go to every host.
    let manifests = locate_manifest_uploads(resolved);
    checks.push(check_host_config(resolved, &fleet, &env_file, &manifests));
    refuse_if_preflight_failed(&checks)?;

    let binary = resolve_release_binary(resolved)?;
    eprintln!("{}", manifest_preflight_notice(&manifests));
    // One release id per fleet run, so every host's `current` names the same release and
    // a rollback has one target.
    let release_id = default_release_id();
    let public_port = config.server.port;
    // kamal-proxy always binds 443 for HTTPS, whatever the app's TLS setting, so refuse a
    // port layout that lands on 443 here rather than fail to bind on the host.
    validate_public_port(public_port).map_err(DeployError::Config)?;
    let proxy = proxy::KamalProxyController::new(resolved.readiness_timeout_secs)
        .with_tls_host(resolved.tls_host.clone());
    // The post-cutover bake (#3069): its limits come from `[deploy.bake]` and
    // the `[[slo]]` tables.
    let bake_policy = resolve_bake_policy(config, options.bake_secs)?;
    if let Some(policy) = &bake_policy {
        eprintln!("{}", policy.describe());
        for warning in &policy.warnings {
            eprintln!("\u{26A0}\u{FE0F}  {warning}");
        }
        eprintln!();
    }
    let metrics_path = bake::metrics_path(&config.actuator.prefix);
    let bake_host = bake::host_header(&config.security.trusted_hosts.hosts);

    run_up_with(
        &FleetUpInput {
            app_name: &resolved.app_name,
            profile: &resolved.profile,
            fleet: &fleet,
            proxy: &proxy,
            checks: &checks,
            env_file: &env_file,
            binary: &binary,
            manifests: &manifests,
            release_id: &release_id,
            public_port,
            media_cfg,
            ffmpeg_bin,
            configured_host_count,
            // Every fact is reduced to a bool HERE so the database URL (credentials
            // and all) never reaches the driver, its errors, or its output.
            db: FleetDatabaseFacts {
                sqlite: writable_db_is_sqlite(&config.database),
                auto_migrate: config.database.auto_migrate,
                auto_migrate_in_production: config.database.auto_migrate_in_production,
            },
            jobs_backend: &config.jobs.backend,
            scheduler_in_process: matches!(
                config.scheduler.backend,
                autumn_web::config::SchedulerBackend::InProcess
            ),
            // By default a halted rollout rolls back the hosts that already cut over.
            // `--no-rollback` stops and changes nothing else.
            auto_rollback: !options.no_rollback,
            bake: bake_policy.as_ref(),
            metrics_path: &metrics_path,
            bake_host: bake_host.as_deref(),
        },
        ssh_executor,
    )
}

/// The bake policy from `[deploy.bake]`, the `[[slo]]` tables and the
/// `--bake-secs` flag (issue #3069). `None` means no bake.
pub(super) fn resolve_bake_policy(
    config: &AutumnConfig,
    flag: Option<u64>,
) -> Result<Option<bake::BakePolicy>, DeployError> {
    let bake_config = config
        .deploy
        .as_ref()
        .map(|deploy| deploy.bake.clone())
        .unwrap_or_default();
    if flag.unwrap_or(bake_config.duration_secs) == 0 {
        return Ok(None);
    }
    let slos =
        autumn_web::slo::validate(&config.slo).map_err(|e| DeployError::Config(e.to_string()))?;
    // The prod profile rejects a request whose Host is not trusted, and
    // `127.0.0.1` is not trusted there. With no trusted host to send, every
    // sample would fail and every deploy would roll back.
    let prod = matches!(config.profile.as_deref(), Some("prod" | "production"));
    let hosts = &config.security.trusted_hosts.hosts;
    if prod && bake::host_header(hosts).is_none() && !hosts.iter().any(|h| h.trim() == "*") {
        return Err(DeployError::Config(
            "the bake needs a trusted host in the prod profile: add your domain to \
             [security.trusted_hosts] hosts, or turn the bake off"
                .to_owned(),
        ));
    }
    bake::resolve_policy(&bake_config, &slos, flag).map_err(DeployError::Config)
}

/// What this project's `[database]` config means for a fleet rollout (issue #1621,
/// §4.8).
///
/// Grouped rather than passed as loose flags because they answer ONE question
/// together — "what happens to the schema during this rollout?" — and because of
/// what is deliberately absent: the database URL itself. It carries credentials, so
/// every fact here is reduced to a bool at the point the URL is resolved, and the
/// rollout driver, its errors and its output can never quote it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct FleetDatabaseFacts {
    /// Whether that URL names a `SQLite` backend (the §4.8 refusal).
    pub(super) sqlite: bool,
    /// `[database] auto_migrate`, verbatim (the §4.8 warning).
    pub(super) auto_migrate: Option<bool>,
    /// `[database] auto_migrate_in_production` — the back-compat alias
    /// `auto_migrate` supersedes.
    pub(super) auto_migrate_in_production: bool,
}

/// Everything the fleet rollout loop needs, already resolved by [`run_up`].
///
/// Every field is either fleet-wide by construction (`release_id`, `env_file`,
/// `binary`, `manifests`, `public_port` — the same bytes reach every host) or the
/// fleet itself. Passing them as data rather than re-deriving them inside the loop
/// is what makes the loop testable: nothing here reads the clock, the filesystem,
/// or a socket.
pub(super) struct FleetUpInput<'a, P: ProxyController> {
    /// The app's stable name (e.g. `"myapp"`, from `Cargo.toml`). A halt
    /// alert's dedup key includes this (issue #2267), so two different apps
    /// sharing one alert destination never fold into one incident.
    pub(super) app_name: &'a str,
    /// The TARGET deploy profile (e.g. `"prod"`). A halt reloads `[alerts]`
    /// under this profile (issue #2267), never the operator's ambient shell
    /// profile.
    pub(super) profile: &'a str,
    /// The rollout targets, in order. Never empty.
    pub(super) fleet: &'a ResolvedFleet,
    /// The proxy controller. kamal-proxy is PER HOST (it binds that host's public
    /// port); it is not a fleet load balancer, so one controller value describes
    /// every host's local proxy.
    pub(super) proxy: &'a P,
    /// The preflight results the per-host executor gates on.
    pub(super) checks: &'a [PreflightCheck],
    /// The secret env-file body, byte-identical on every host.
    pub(super) env_file: &'a exec::Secret,
    /// Local path to the release binary uploaded to every host.
    pub(super) binary: &'a Path,
    /// Config manifests uploaded into every host's release dir.
    pub(super) manifests: &'a [exec::ManifestUpload],
    /// The ONE release id for this run.
    pub(super) release_id: &'a str,
    /// The app's public port, fronted by each host's proxy.
    pub(super) public_port: u16,
    /// `MediaMTX` host provisioning config.
    pub(super) media_cfg: &'a media::MediaMtxHostConfig,
    /// Resolved `FFmpeg` binary path for the media preflight.
    pub(super) ffmpeg_bin: &'a str,
    /// How many hosts the CONFIG declares, before `--only` narrowed `fleet`
    /// (issue #1621, §3.2/§4.8).
    ///
    /// Two things turn on this rather than on `fleet.hosts.len()`:
    ///
    /// - The §4.8 refusals describe a TOPOLOGY (one `SQLite` file per machine, N
    ///   `MediaMTX` daemons, N ACME clients racing for one certificate). Deploying
    ///   a subset of that topology does not make it safe, so `--only` must not be a
    ///   way to sneak past them.
    /// - The byte-identical single-host path (AC-1) is for a config that declares
    ///   ONE host — not for a three-host fleet narrowed to one. A narrowed rollout
    ///   keeps the fleet framing, the state table and the compensation semantics,
    ///   because the other two hosts still exist and are still on another release.
    pub(super) configured_host_count: usize,
    /// What this project's `[database]` config means for the rollout — resolved
    /// once in the prologue, never re-read here.
    pub(super) db: FleetDatabaseFacts,
    /// `[jobs] backend`, verbatim — for the per-host background-work warning
    /// (AC-8). Not a secret and not host-derived; see
    /// [`fleet_shared_backend_warning`].
    ///
    /// [`fleet_shared_backend_warning`]: super::fleet_refusals::fleet_shared_backend_warning
    pub(super) jobs_backend: &'a str,
    /// Whether `[scheduler] backend` is the per-process timer (the default), for
    /// the same warning.
    pub(super) scheduler_in_process: bool,
    /// Whether a halted rollout automatically compensates the hosts that already
    /// cut over (issue #1621, §4.7). `true` in production; `false` is halt-and-freeze
    /// — the rollout stops and reports, leaving every host exactly as it is for
    /// inspection. The operator-facing `--no-rollback` flag that sets it lands with
    /// the fleet CLI surface; today it is an internal seam so the freeze path is
    /// tested, not dead.
    pub(super) auto_rollback: bool,
    /// The post-cutover bake (issue #3069). `None`: no bake.
    pub(super) bake: Option<&'a bake::BakePolicy>,
    /// The app's `/actuator/metrics` path, which the bake samples.
    pub(super) metrics_path: &'a str,
    /// A `Host` header for the bake's metric requests, from
    /// `[security.trusted_hosts]`. The `prod` profile rejects `127.0.0.1`.
    pub(super) bake_host: Option<&'a str>,
}

/// One host's read-only probe result: everything the rollout needs to know about
/// that host, decided BEFORE any host is touched.
pub(super) struct HostProbeState {
    /// First deploy vs redeploy.
    pub(super) mode: fleet::HostMode,
    /// That host's own blue/green slot layout.
    pub(super) slots: exec::SlotPlan,
    /// Whether that host's live-slot marker drifted and must be repaired as the
    /// first op of its sequence.
    pub(super) repair: bool,
    /// Proxy options the durability re-register must preserve on that host (#2074).
    pub(super) reregister_options: exec::ProxyServiceOptions,
    /// Operator-facing description of the path this host takes.
    pub(super) banner: String,
    /// Whether this host has no usable reverse-proxy binary and this deploy must
    /// install one as the FIRST op of that host's turn (issue #1607, AC-1).
    pub(super) needs_proxy_install: bool,
    /// A concurrent `server.port` change to apply AFTER the cutover (issue #2073,
    /// Option C phase 4) — `None` on a first deploy or an unchanged redeploy port.
    pub(super) port_move: Option<exec::PublicPortMove>,
}

/// Whether this host's deploy may prepare the target by installing a missing proxy
/// binary — the `[deploy] install_proxy` knob, projected onto the executor-level
/// type (issue #1607, AC-1).
pub(super) const fn provisioning(cfg: &ResolvedDeployConfig) -> exec::ProxyProvisioning {
    if cfg.install_proxy {
        exec::ProxyProvisioning::Auto
    } else {
        exec::ProxyProvisioning::Disabled
    }
}

/// Probe ONE host read-only and apply every fail-closed refusal to it.
///
/// This runs for EVERY host before the first host is mutated (issue #1621, §4.3),
/// which is what makes a fleet rollout all-or-nothing at the refusal level: a
/// drifted host in position 3 refuses the rollout while hosts 1 and 2 are still
/// serving their old releases, instead of being discovered after two cutovers.
///
/// The refusals themselves are the UNCHANGED single-host guards; the only fleet
/// addition is that their messages name the host when there is more than one (a
/// single-host deploy keeps the exact pre-#1621 text).
pub(super) fn probe_host_for_up<E, P>(
    cfg: &ResolvedDeployConfig,
    input: &FleetUpInput<'_, P>,
    executor: &E,
) -> Result<HostProbeState, DeployError>
where
    E: exec::DeployExecutor,
    P: ProxyController,
{
    let host = cfg.host.as_deref().unwrap_or_default();
    // Ask what the driver asks, not `fleet.is_single()`: an `--only` repair of a
    // multi-host fleet must still name the host.
    let single = is_single_host_deploy(input.fleet, input.configured_host_count);
    // Name the host in the message, never in an op label: labels are `&'static str`, and
    // the auto-rollback boundary lookup and exact-vector tests match on them.
    let scoped = |message: String| {
        if single {
            message
        } else {
            format!("host {host}: {message}")
        }
    };

    // Read-only (#1607, #2053): a compatible proxy passes, a drifted one aborts and is
    // never replaced, and a missing one is only marked; the install is the first op of
    // this host's turn.
    let needs_proxy_install = matches!(
        exec::assess_proxy_readiness(input.proxy, executor, provisioning(cfg))
            .map_err(|e| DeployError::Exec(scoped(e.to_string())))?,
        exec::ProxyReadiness::NeedsInstall
    );

    // The same round-trip captures `kamal-proxy list`, so a stale live-slot marker can be
    // reconciled with the proxy (#1938).
    let probe = exec::probe_deploy_state(cfg, executor)
        .map_err(|e| DeployError::Exec(scoped(e.to_string())))?;

    // Refuse a release-dir collision. The release id has one-second granularity, so a fast
    // retry reuses it, and re-uploading into the dir `shared/previous-release` names
    // would make the next rollback roll forward.
    match exec::probe_release_dir(cfg, input.release_id, executor)
        .map_err(|e| DeployError::Exec(scoped(e.to_string())))?
    {
        exec::ReleaseDirState::Absent => {}
        exec::ReleaseDirState::Present => {
            return Err(DeployError::Config(scoped(format!(
                "release directory {}/{} already exists — a previous run of this release \
                 id already wrote into it, and re-uploading would put the NEW binary in \
                 the directory `shared/previous-release` points at (so a rollback would \
                 roll FORWARD). Wait a second and re-run `autumn deploy up`, or remove \
                 that directory if you are certain it is stale. Tracked in #1621.",
                cfg.releases_dir(),
                input.release_id,
            ))));
        }
        exec::ReleaseDirState::Unreadable => {
            return Err(DeployError::Config(scoped(format!(
                "cannot verify whether release directory {}/{} already exists (the probe \
                 returned neither sentinel), so a release-id collision cannot be ruled \
                 out and the deploy is refused rather than risk overwriting the release \
                 `shared/previous-release` points at. Tracked in #1621.",
                cfg.releases_dir(),
                input.release_id,
            ))));
        }
    }

    match probe.mode {
        exec::DeployMode::First => Ok(HostProbeState {
            mode: fleet::HostMode::from_deploy_mode(&probe.mode),
            slots: exec::SlotPlan::first(input.public_port),
            repair: false,
            // A first deploy registers the NEW config's options; there is no old
            // release whose options could need preserving.
            reregister_options: input.proxy.proxy_service_options(),
            banner: "first deploy".to_owned(),
            needs_proxy_install,
            port_move: None,
        }),
        exec::DeployMode::Redeploy { live_slot } => {
            // A `server.port` change (#2073): every op through the old release's drain uses the
            // port the live release runs on (`old_port`); the move is a later phase (see
            // `run_up_with`). An unreadable proxy unit fails closed.
            let port_move =
                resolve_public_port_move(&probe.installed_proxy_port, input.public_port)
                    .map_err(|message| DeployError::Config(scoped(message)))?;
            let effective_public_port = port_move.map_or(input.public_port, |m| m.old_port);
            // An unreadable `shared/proxy-options` marker hides the old release's TLS host, so it
            // cannot be preserved across the proxy restart: refuse before any op runs (#2074).
            refuse_unprovable_proxy_options(&probe.last_proxy_options)
                .map_err(|message| DeployError::Config(scoped(message)))?;
            // Re-register the still-live old release with its recorded options (#2074). With no
            // marker (a host deployed before it existed) use the new config: there is nothing to
            // preserve. `cutover_ops` writes the marker for next time.
            let reregister_options = match &probe.last_proxy_options {
                exec::ProxyOptionsMarker::Options(old) => old.clone(),
                _ => input.proxy.proxy_service_options(),
            };
            // Reconcile the live-slot marker with the proxy, on the port the proxy actually runs
            // on. A clear disagreement trusts the proxy, so the candidate never restarts the live
            // slot; an unclear proxy signal keeps the marker (#1938).
            let reconcile = exec::reconcile_live_slot(
                live_slot,
                &probe.proxy_list,
                &cfg.service_name,
                effective_public_port,
            );
            if let Some(warn) = &reconcile.warn {
                // autumn-cli installs no tracing subscriber, so operator-facing warnings go to
                // stderr.
                eprintln!("\u{26A0}\u{FE0F}  {}", scoped(warn.clone()));
            }
            let slots = exec::SlotPlan::redeploy(effective_public_port, reconcile.live_slot);
            let mut banner = format!(
                "zero-downtime redeploy ({} \u{2192} {})",
                slots.live_slot, slots.candidate_slot
            );
            if let Some(mv) = port_move {
                banner = format!(
                    "{banner}, then moving server.port {} \u{2192} {}",
                    mv.old_port, mv.new_port
                );
            }
            Ok(HostProbeState {
                mode: fleet::HostMode::from_deploy_mode(&probe.mode),
                slots,
                repair: reconcile.repair,
                reregister_options,
                banner,
                needs_proxy_install,
                port_move,
            })
        }
    }
}
