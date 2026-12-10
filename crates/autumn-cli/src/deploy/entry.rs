//! The `autumn deploy` entry point.

use autumn_web::config::AutumnConfig;

use super::db_target::{
    resolve_project_name, sqlite_plan_note, status_public_port, with_sqlite_data_contract,
};
use super::fleet;
use super::maintenance::run_fleet_maintenance_with;
use super::output::print_plan;
use super::preflight_run::run_check;
use super::resolved::{ResolvedDeployConfig, deploy_host_list, select_hosts, ssh_executor};
use super::resolved_fleet::ResolvedFleet;
use super::rollback::run_rollback;
use super::runtime_config::{load_media_host_config, load_runtime_config};
use super::status::run_status;
use super::types::{DeployAction, DeployError, DeployOptions};
use super::up::run_up;

// ── Command entrypoint ───────────────────────────────────────────────────────

/// The policy row `autumn deploy`'s remote actions are refused under, quoted
/// verbatim from [`crate::platform::POLICY`] — `tier_two_windows_error` panics
/// on a name the policy does not carry, so this is checked by every test that
/// builds a refusal.
pub(super) const DEPLOY_TIER_TWO_POLICY_COMMAND: &str =
    "autumn deploy up / rollback / status / maintenance";

/// Whether an action opens an SSH session to a remote host.
///
/// This is the line the platform policy is drawn on (#1616). The remote actions
/// shell out to `ssh`/`sh`, and `up`/`rollback`/`maintenance` additionally stage
/// the environment file — carrying the app's signing secret and database
/// password — through `exec::stage_temp_file`, whose `chmod 0600` is
/// `#[cfg(unix)]`. On native Windows that file would be written with whatever
/// the containing directory's ACLs happen to be, which is the silent
/// degradation the policy forbids.
///
/// `check` and `plan` are on the other side of that line: `plan` renders the
/// systemd unit and step list from `resolved` alone, and `check` grades the
/// project config plus an `ssh_reachability` probe that is a portable
/// [`TcpStream::connect_timeout`] — no `ssh` binary, no staged file, nothing
/// written anywhere. They are Tier 1 on Windows, and they are precisely how a
/// Windows developer validates a deploy config *before* switching to WSL2 to
/// run it.
///
/// The match is deliberately exhaustive with no wildcard arm: a new
/// [`DeployAction`] must be classified here or the crate does not compile, so a
/// remote action can never default into "runs natively on Windows".
///
/// [`TcpStream::connect_timeout`]: std::net::TcpStream::connect_timeout
pub(super) const fn reaches_a_remote_host(action: DeployAction) -> bool {
    match action {
        DeployAction::Check | DeployAction::Plan => false,
        DeployAction::Up
        | DeployAction::Rollback
        | DeployAction::Status
        | DeployAction::MaintenanceOn
        | DeployAction::MaintenanceOff => true,
    }
}

/// The refusal for a native-Windows `autumn deploy` action that reaches a remote
/// host, or `None` when the action is local-only or the host is supported.
///
/// Refusing up front — before any config load, SSH probe or temp file — is what
/// keeps Tier 2 from being a silent degradation (#1616).
///
/// Takes the OS family as a string so the Windows branch is covered by tests on
/// every host.
pub(super) fn windows_deploy_refusal(os: &str, action: DeployAction) -> Option<String> {
    (os == "windows" && reaches_a_remote_host(action))
        .then(|| crate::platform::tier_two_windows_error(DEPLOY_TIER_TWO_POLICY_COMMAND))
}

/// Run the requested `autumn deploy` subcommand.
///
/// # Errors
///
/// Returns [`DeployError::UnsupportedPlatform`] when a remote-host action is
/// invoked on native Windows (those paths are Tier 2 / WSL2, see #1616;
/// `check` and `plan` are local-only and run natively),
/// [`DeployError::Config`] when the project config cannot be loaded, and
/// [`DeployError::PreflightFailed`] when `check` finds a failing grader.
pub fn run(action: DeployAction, options: &DeployOptions) -> Result<(), DeployError> {
    // Refuse before anything else: no config load, no SSH probe, no temp file.
    if let Some(refusal) = windows_deploy_refusal(std::env::consts::OS, action) {
        return Err(DeployError::UnsupportedPlatform(refusal));
    }
    // Ambient load (the operator's profile, `dev` by default), used only to read `[deploy]`.
    // Lenient on unknown roots (#2063): the CLI cannot know the app's plugin set, so a
    // plugin table such as `[media]` must not fail it. Core sections stay strict, and app
    // boot remains the strict gate.
    let ambient_config = AutumnConfig::load_lenient_unknown_roots()
        .map_err(|e| DeployError::Config(e.to_string()))?;
    let deploy_cfg = ambient_config.deploy.unwrap_or_default();
    // Refuse a malformed host list before any other work, so the operator gets one message
    // rather than a preflight report against targets we cannot interpret.
    let host_list = deploy_host_list(&deploy_cfg).map_err(DeployError::Config)?;
    // Resolved before any probe, so a mistyped host name fails fast and names itself.
    let targets = select_hosts(&host_list, &options.only).map_err(DeployError::Config)?;
    // A narrowed rollout is a deliberate repair lever that leaves the fleet on two
    // versions, so it is never silent.
    for line in fleet::only_selection_warning_lines(&host_list, &targets) {
        eprintln!("{line}");
    }
    let resolved = ResolvedDeployConfig::resolve(&deploy_cfg, &resolve_project_name())
        .map_err(DeployError::Config)?;

    // Only `plan` and `up` load `[media]` (#1974), and an invalid table aborts them. `check`
    // and `rollback` do not touch media, so a media typo must not block a rollback.
    match action {
        // `plan` is a dry run: it loads the target profile only to classify `[database]` and
        // show the SQLite data steps (#2589). If the config does not load, the plan omits
        // those steps and says so.
        DeployAction::Plan => {
            let (media_cfg, _ffmpeg_bin) = load_media_host_config(&resolved)?;
            let (planned, note) = match load_runtime_config(&resolved.profile) {
                Ok(config) => (
                    with_sqlite_data_contract(&resolved, &config),
                    sqlite_plan_note(&config, &resolved),
                ),
                Err(e) => (
                    resolved.clone(),
                    Some(format!(
                        "the `{}` profile config did not load, so SQLite data steps are not \
                         shown: {e}",
                        resolved.profile
                    )),
                ),
            };
            print_plan(&planned, &host_list, &media_cfg, note.as_deref());
            Ok(())
        }
        // These grade (and `up` uploads) the signing secret and DB URL, so they load the
        // TARGET deploy profile, not the operator's ambient config. Neither loads media.
        DeployAction::Check => run_check(
            &load_runtime_config(&resolved.profile)?,
            &resolved,
            &targets,
            host_list.len(),
        ),
        DeployAction::Rollback => run_rollback(
            &load_runtime_config(&resolved.profile)?,
            &resolved,
            &targets,
            host_list.len(),
        ),
        // Read-only fleet surfaces: they resolve through `ResolvedFleet::resolve` and load no
        // media config.
        DeployAction::Status => {
            let fleet = ResolvedFleet::resolve(&deploy_cfg, &resolve_project_name())
                .map_err(DeployError::Config)?;
            // `status` needs only `server.port`, so an unrelated invalid production setting must
            // not take it offline mid-incident. See `status_public_port`.
            let port = status_public_port(&resolved)?;
            run_status(
                &port,
                &resolved.app_name,
                &resolved.profile,
                &fleet,
                options,
            )
        }
        DeployAction::MaintenanceOn | DeployAction::MaintenanceOff => {
            let fleet = ResolvedFleet::resolve(&deploy_cfg, &resolve_project_name())
                .map_err(DeployError::Config)?;
            // The live slot is found by mapping the proxy's routed port through the public port,
            // resolved as `status` does (same degraded fallback): maintenance is switched
            // mid-incident too.
            let port = status_public_port(&resolved)?;
            run_fleet_maintenance_with(
                &fleet,
                &port,
                &resolved.profile,
                action,
                options.maintenance.as_ref(),
                ssh_executor,
            )
        }
        DeployAction::Up => {
            let (media_cfg, ffmpeg_bin) = load_media_host_config(&resolved)?;
            run_up(
                &load_runtime_config(&resolved.profile)?,
                &resolved,
                &targets,
                host_list.len(),
                &media_cfg,
                &ffmpeg_bin,
                options,
            )
        }
    }
}
