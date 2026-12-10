//! Plan output, media host steps and the env file.

use autumn_web::config::AutumnConfig;

use super::db_target::resolve_writable_db_url;
use super::plan::{build_deploy_plan, render_systemd_unit};
use super::preflight_run::report_preflight;
use super::resolved::ResolvedDeployConfig;
use super::resolved_fleet::ResolvedFleet;
use super::types::DeployError;
use super::{exec, fleet, media};

/// Print the `deploy plan` dry-run: the rendered slot unit, the ordered per-host
/// steps, the fleet rollout section (multi-host only), and the `MediaMTX` section
/// (media-enabled only).
///
/// `hosts` is the ordered target list from [`deploy_host_list`] — the rollout
/// order. When it holds at most one entry, nothing fleet-specific is printed, so
/// single-host output stays byte-identical to pre-#1621 (AC-1); the differential
/// proof is `deploy_plan_output_is_identical_for_host_and_a_single_entry_hosts_list`.
///
/// [`deploy_host_list`]: super::resolved::deploy_host_list
pub(super) fn print_plan(
    resolved: &ResolvedDeployConfig,
    hosts: &[String],
    media_cfg: &media::MediaMtxHostConfig,
    sqlite_note: Option<&str>,
) {
    println!("\u{1F342} autumn deploy plan (dry-run)\n");
    println!("systemd unit ({}.service):\n", resolved.service_name);
    println!("{}", render_systemd_unit(resolved));

    println!("Deploy steps (zero-downtime):");
    for (i, step) in build_deploy_plan(resolved).iter().enumerate() {
        println!("  {}. [{}] {}", i + 1, step.label, step.description);
    }
    if let Some(note) = sqlite_note {
        println!("\n  SQLite data file: {note}");
    }

    // Each host runs the steps above; for a real fleet, print the host order and where the
    // one fleet-wide migration runs.
    if hosts.len() > 1 {
        for line in fleet::fleet_plan_lines(hosts) {
            println!("{line}");
        }
    }
    // The `[[deploy.groups]]` role of each host. Printed only with groups.
    for line in fleet::fleet_role_lines(&ResolvedFleet::from_targets(resolved, hosts).hosts) {
        println!("{line}");
    }

    if media_cfg.enabled {
        print_media_plan(media_cfg);
    }
}

/// Print the `MediaMTX` host-provisioning section of `deploy plan` — the rendered
/// systemd unit, the ordered provisioning ops, and the CSP origins the app must
/// allow. Pure output; runs nothing.
pub(super) fn print_media_plan(media_cfg: &media::MediaMtxHostConfig) {
    let controller = media::MediaMtxController::new(media_cfg.clone());
    println!(
        "\nMediaMTX host provisioning (media unit {}.service):\n",
        media_cfg.unit_name
    );
    println!("{}", media::render_mediamtx_unit(media_cfg));
    if media_cfg.install_binary {
        println!(
            "Before cutover: [media-install-binary] installs MediaMTX {} at {} if nothing \
             is there (pinned image digest).",
            media::MEDIAMTX_KNOWN_GOOD_VERSION,
            media_cfg.binary_path,
        );
    }
    println!("MediaMTX provisioning steps:");
    for (i, op) in controller.ensure_installed_ops().iter().enumerate() {
        println!("  {}. [{}]", i + 1, op.label());
    }
    println!(
        "\nMediaMTX doctor checks at `deploy up`: {}, {}, {}, {}, {}, {}",
        media::CHECK_MEDIAMTX_PORTS_DISTINCT,
        media::CHECK_MEDIAMTX_PORTS_MATCH_BASES,
        media::CHECK_FFMPEG_PREFLIGHT,
        media::CHECK_MEDIAMTX_BINARY,
        media::CHECK_RECORDINGS_DIR_WRITABLE,
        media::CHECK_MEDIAMTX_PORTS_AVAILABLE,
    );
    println!(
        "CSP: the app must allow these MediaMTX origins in connect-src/media-src \
         (frame-src for WebRTC): {}",
        media_cfg.required_csp_origins().join(", "),
    );
}

/// Grade the media host with the fail-closed, **non-mutating** doctor checks
/// (`FFmpeg` preflight, `MediaMTX` binary, recordings dir writable/creatable,
/// ports distinct/available, ports matching the app's base URLs) and abort the
/// deploy on any **blocking** failure — so a
/// host that cannot serve media fails fast BEFORE the app deploy touches
/// anything. A **deferred** check (an env/interpolation-indirected
/// `[media.ffmpeg] bin` the deployed service resolves from its own runtime
/// environment) is surfaced as a warning and does **not** abort — the service
/// resolves `FFmpeg` at runtime, so blocking the deploy here would be wrong,
/// while a concrete literal `FFmpeg` path that is missing/not-executable still
/// fails closed (see [`media::ffmpeg_preflight`] and
/// [`PreflightCheck::blocking`]). A no-op when `[media.mediamtx]` is not enabled.
/// This writes and restarts nothing; the mutating provisioning is deferred to
/// [`provision_media_host`], which runs only after the app cutover succeeds.
///
/// [`PreflightCheck::blocking`]: super::resolved_fleet::PreflightCheck::blocking
pub(super) fn check_media_host_preflight(
    media_cfg: &media::MediaMtxHostConfig,
    ffmpeg_bin: &str,
    executor: &impl exec::DeployExecutor,
) -> Result<(), DeployError> {
    if !media_cfg.enabled {
        return Ok(());
    }
    eprintln!("\u{1F3A5} media host preflight (autumn-media)\n");

    let checks = media::collect_media_doctor_checks(executor, media_cfg, ffmpeg_bin);
    let failed = report_preflight(&checks);
    if failed > 0 {
        return Err(DeployError::PreflightFailed(failed));
    }
    Ok(())
}

/// Provision `MediaMTX` as a systemd unit over the live executor — write the
/// rendered `mediamtx.yml` + unit and enable/restart the service (issue #1974,
/// Slice 7). A no-op when `[media.mediamtx]` is not enabled.
///
/// **Runs only AFTER the app deploy/cutover has fully succeeded.** The app deploy
/// rolls back on failure (readiness-gate miss, migration failure) and leaves the
/// OLD release serving; there is deliberately no media teardown restoring the
/// previous `mediamtx.yml`, so mutating (and possibly restarting) the host
/// `MediaMTX` unit BEFORE the app is committed would strand a rolled-back release
/// against a media daemon whose ports/recording-paths/matchers just moved.
/// Deferring the mutation until the deploy is committed means a failed/rolled-back
/// app deploy never writes or restarts `MediaMTX`. The non-mutating doctor checks
/// already ran up front in [`check_media_host_preflight`].
pub(super) fn provision_media_host(
    media_cfg: &media::MediaMtxHostConfig,
    executor: &impl exec::DeployExecutor,
) -> Result<(), DeployError> {
    if !media_cfg.enabled {
        return Ok(());
    }
    eprintln!("\u{1F3A5} provisioning MediaMTX host (autumn-media)\n");

    let controller = media::MediaMtxController::new(media_cfg.clone());
    exec::run_ops(&controller.ensure_installed_ops(), executor)
        .map_err(|e| DeployError::Exec(e.to_string()))?;
    eprintln!(
        "\u{2705} MediaMTX provisioned ({}.service)",
        media_cfg.unit_name
    );
    Ok(())
}

/// The pre-cutover ops that install the pinned `MediaMTX` binary (#1974).
///
/// Empty unless `[media.mediamtx]` is enabled with `install_binary = true`.
/// The op skips a host that already has an executable at `binary_path`.
pub(super) fn media_binary_install_ops(
    media_cfg: &media::MediaMtxHostConfig,
) -> Vec<exec::DeployOp> {
    media::MediaMtxController::new(media_cfg.clone()).binary_install_ops()
}

/// Build the secret env-file body sourced by the systemd unit's
/// `EnvironmentFile`. Emits the runtime profile selector (`AUTUMN_ENV`, from the
/// resolved `[deploy] profile`, default `prod`) so the deployed app never
/// silently boots under the `dev` fallback, alongside the values the app needs
/// at runtime (the signing secret and the writable database URL). The result is
/// wrapped in [`exec::Secret`] so it is never logged (AC-5). The profile is a
/// plain non-secret value; secret handling is unchanged.
pub(super) fn build_env_file(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
) -> exec::Secret {
    let mut body = String::new();
    body.push_str("AUTUMN_ENV=");
    body.push_str(&resolved.profile);
    body.push('\n');
    if let Some(secret) = config
        .security
        .signing_secret
        .secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body.push_str("AUTUMN_SECURITY__SIGNING_SECRET=");
        body.push_str(secret);
        body.push('\n');
    }
    if let Some(url) = resolve_writable_db_url(&config.database) {
        body.push_str("AUTUMN_DATABASE__URL=");
        body.push_str(url);
        body.push('\n');
    }
    exec::Secret::new(body)
}
