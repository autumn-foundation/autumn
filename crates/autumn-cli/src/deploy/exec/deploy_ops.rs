//! First-deploy and cutover op sequences.

use super::super::ResolvedDeployConfig;
use super::super::proxy::ProxyController;
use std::path::Path;

use super::execute::readiness_poll_shell;
use super::markers::{
    PrevMarkerFallback, commit_markers_command, loopback_upstream, proxy_unit_snapshot_path,
    record_live_slot, record_proxy_options,
};
use super::migrate::release_migrate_command;
use super::ops::{
    DeployOp, FileContents, ManifestUpload, RemoteCommand, Secret, manifest_upload_ops,
};
use super::probe::ProxyServiceOptions;
use super::slots::{
    LAST_DEPLOY_DEPLOYED, MigrateStep, SlotPlan, previous_release_marker, slot_unit_name,
    unit_service_word,
};
use super::sqlite_data::{
    prune_releases_shell, sqlite_data_adopted_op, sqlite_data_dir_guard_op, sqlite_data_link_op,
};
use super::ssh::shell_quote;

/// Build the ordered FIRST-deploy operation sequence (Slice 1 + proxy front).
///
/// Pure — performs no I/O; `release_id` and the [`SlotPlan`] are injected for
/// determinism. The initial release takes the blue slot on a private loopback
/// port and the proxy is installed on the public port and routed at it, so a
/// later redeploy has a live upstream to flip away from. The sequence:
///
/// 1. install + supervise the proxy on the public port,
/// 2. prepare remote dirs,
/// 3. upload the release binary (`0755`),
/// 4. write the secret env file (`0600`, AC-5),
/// 5. write the blue slot's systemd unit (binds `127.0.0.1:{blue_port}`),
/// 6. point `current` at the new release,
/// 7. `systemctl daemon-reload` (loads the unit; starts nothing),
/// 8. run pending migrations (`AUTUMN_MIGRATE=1` one-shot) — [`MigrateStep::Run`]
///    for a single-host first deploy and for the fleet host carrying the
///    migration, [`MigrateStep::Skip`] for the rest,
/// 9. `systemctl enable {service}-blue.service && systemctl restart
///    {service}-blue.service` (restart, not `enable --now`, so an already-active
///    slot always relaunches the freshly written unit — see the op's comment),
/// 10. record the live slot marker,
/// 11. clear the previous-release marker (a first deploy has no previous),
/// 12. bounded `/ready` poll on the blue loopback port,
/// 13. route the proxy at `127.0.0.1:{blue_port}`.
///
/// # Why the migration sits EARLIER here than in [`cutover_ops`]
///
/// The redeploy path starts the candidate first and migrates while the old
/// release keeps serving. A first deploy has no old release to protect and no
/// running process to keep warm, so the migration runs BEFORE the unit is started:
/// an app booted against a schema that was never applied can crash-loop under
/// systemd's restart policy long before the readiness gate reports anything
/// useful. Both positions are pre-cutover, which is what AC-3 requires — nothing
/// takes traffic until the migration has succeeded.
#[must_use]
// Each parameter is a distinct injected input, so the builder stays pure and testable.
#[allow(clippy::too_many_arguments)]
pub fn first_deploy_ops(
    cfg: &ResolvedDeployConfig,
    proxy: &impl ProxyController,
    unit: &str,
    env_file: Secret,
    binary_local: &Path,
    manifests: &[ManifestUpload],
    release_id: &str,
    plan: &SlotPlan,
    migrate: MigrateStep,
) -> Vec<DeployOp> {
    let release_dir = format!("{}/{release_id}", cfg.releases_dir());
    let remote_binary = format!("{release_dir}/{}", cfg.app_name);
    let shared_dir = cfg.shared_dir();
    let env_path = cfg.env_file();
    let current = cfg.current_symlink();
    let unit_name = slot_unit_name(&cfg.service_name, plan.candidate_slot);
    let unit_path = format!("/etc/systemd/system/{unit_name}.service");

    let mut ops = proxy.ensure_installed_ops(plan.public_port);
    ops.push(DeployOp::Run(RemoteCommand::new(
        "prepare-dirs",
        format!(
            "mkdir -p {} {}",
            shell_quote(&release_dir),
            shell_quote(&shared_dir)
        ),
    )));
    // Keep the SQLite data file out of the release dir (#1909). Runs before the migrate one-shot so
    // the migration and the app open the same file.
    ops.extend(sqlite_data_dir_guard_op(cfg).map(DeployOp::Run));
    ops.extend(sqlite_data_link_op(cfg, &release_dir).map(DeployOp::Run));
    ops.push(DeployOp::UploadFile {
        label: "upload-binary",
        local: binary_local.to_path_buf(),
        remote_path: remote_binary,
        mode: Some(0o755),
    });
    // Upload the config manifest(s) into the release dir so the app loads the intended config, not
    // built-in defaults (#1952). The slot unit points AUTUMN_MANIFEST_DIR here, so a rollback reads
    // that release's own manifest.
    ops.extend(manifest_upload_ops(&release_dir, manifests));
    ops.extend([
        DeployOp::WriteFile {
            label: "write-env",
            contents: FileContents::Secret(env_file),
            remote_path: env_path,
            // 0600: secrets must not be world-readable.
            mode: Some(0o600),
        },
        DeployOp::WriteFile {
            label: "write-unit",
            contents: FileContents::Plain(unit.to_owned()),
            remote_path: unit_path,
            mode: Some(0o644),
        },
        DeployOp::Run(RemoteCommand::new(
            "link-current",
            format!(
                "ln -sfn {} {}",
                shell_quote(&release_dir),
                shell_quote(&current)
            ),
        )),
        DeployOp::Run(RemoteCommand::new(
            "daemon-reload",
            "systemctl daemon-reload",
        )),
    ]);
    // Pending migrations run before the release starts (#1607). `systemd-run --wait` returns the
    // child's exit status, so a failed migration stops `run_ops`: the slot never starts, the proxy
    // never routes to it, and the caller's teardown removes the release.
    //
    // It sits after `daemon-reload`, which starts nothing, so `daemon-reload` is a pre-migrate step
    // on both builders (see [`PRE_MIGRATE_LABELS`]). `MigrateStep::Skip` omits only this op, since
    // a fleet migrates once.
    if matches!(migrate, MigrateStep::Run) {
        ops.push(DeployOp::Run(release_migrate_command(cfg, &release_dir)));
    }
    // The migration creates the SQLite database on a first deploy, so the marker telling later
    // deploys it must exist is recorded here (#2589).
    ops.extend(sqlite_data_adopted_op(cfg).map(DeployOp::Run));
    ops.extend([
        // `enable` persists across reboots; `restart`, unlike `enable --now`, relaunches an
        // already-active unit, so a slot left running by drift loads the new unit instead of
        // serving a stale process. `daemon-reload` ran above.
        DeployOp::Run(RemoteCommand::new(
            "enable-now",
            format!(
                "systemctl enable {unit} && systemctl restart {unit}",
                unit = unit_service_word(&unit_name)
            ),
        )),
        DeployOp::Run(record_live_slot(
            cfg,
            plan.candidate_slot,
            plan.candidate_port,
        )),
        // Record the proxy TLS/host options this deploy registers (#2074) so the next redeploy's
        // re-register preserves them.
        DeployOp::Run(record_proxy_options(cfg, &proxy.proxy_service_options())),
        // No previous release on a first deploy: clear any stale marker so rollback reports
        // NoPreviousRelease instead of pointing at a removed release.
        DeployOp::Run(RemoteCommand::new(
            "clear-previous",
            format!("rm -f {}", shell_quote(&previous_release_marker(cfg))),
        )),
        DeployOp::Run(RemoteCommand::new(
            "readiness-gate",
            readiness_poll_shell(plan.candidate_port, cfg.readiness_timeout_secs),
        )),
    ]);
    // Route rather than flip: a first deploy has no prior upstream.
    ops.push(proxy.route_op(&cfg.service_name, &loopback_upstream(plan.candidate_port)));
    ops
}

/// Build the ordered zero-downtime REDEPLOY cutover sequence (Slice 2, AC-2/AC-3).
///
/// Pure — performs no I/O; `release_id` and the redeploy [`SlotPlan`] are injected
/// for determinism. The candidate is stood up on the idle slot's separate
/// loopback port while the live release keeps serving; migrations run BEFORE the
/// flip; the proxy flip only swaps traffic after the candidate passes its
/// readiness gate. Because [`run_ops`] stops at the first failure, a failed
/// migration or readiness timeout aborts here with the old release still serving
/// (no flip, no drain, no promote). The sequence:
///
/// 0. refresh the shared proxy unit (issue #2070) — rewrite the reboot-durable
///    unit so an existing host adopts it on upgrade, restarting + re-registering the
///    live upstream ONLY when the unit actually changed (an unchanged unit does
///    nothing, preserving steady-state behavior),
/// 1. prepare remote dirs,
/// 2. upload the release binary (`0755`),
/// 3. write the secret env file (`0600`, AC-5),
/// 4. write the candidate slot's systemd unit (binds `127.0.0.1:{candidate_port}`),
/// 5. `systemctl daemon-reload`,
/// 6. start the candidate via `enable` + `restart` (old release untouched;
///    restart, not `enable --now`, so an already-active slot relaunches the
///    freshly written unit — see the op's comment),
/// 7. run pending migrations BEFORE cutover (`AUTUMN_MIGRATE=1` one-shot) — the
///    ONLY step this builder parameterises: `migrate` is [`MigrateStep::Run`] for
///    a single-host deploy and for the one fleet host that carries the migration,
///    and [`MigrateStep::Skip`] for every other fleet host (issue #1621, AC-4).
///    `Skip` omits this op and nothing else,
/// 8. bounded `/ready` poll on the candidate's separate loopback port,
/// 9. health-gated proxy flip old→candidate (THE cutover),
/// 10. commit the state markers as ONE atomic remote op (#1938): record the
///     previous-release marker (the release being replaced: its dir + live slot)
///     BEFORE `current` moves off it, promote `current` to the new release, then
///     record the live slot marker — each marker written via temp-file + `mv`,
///     the whole thing landing or failing as a unit,
/// 11. drain (stop) the old release,
/// 12. prune old releases beyond `keep_releases`, always protecting the releases
///     `current` and the previous-release marker point at (rollback targets).
///
/// [`run_ops`]: super::run::run_ops
#[must_use]
// Each parameter is a distinct injected input; see `first_deploy_ops`.
#[allow(clippy::too_many_arguments)]
pub fn cutover_ops(
    cfg: &ResolvedDeployConfig,
    proxy: &impl ProxyController,
    unit: &str,
    env_file: Secret,
    binary_local: &Path,
    manifests: &[ManifestUpload],
    release_id: &str,
    plan: &SlotPlan,
    reregister_options: &ProxyServiceOptions,
    migrate: MigrateStep,
) -> Vec<DeployOp> {
    let release_dir = format!("{}/{release_id}", cfg.releases_dir());
    let remote_binary = format!("{release_dir}/{}", cfg.app_name);
    let shared_dir = cfg.shared_dir();
    let env_path = cfg.env_file();
    let current = cfg.current_symlink();
    let candidate_unit = slot_unit_name(&cfg.service_name, plan.candidate_slot);
    let candidate_unit_path = format!("/etc/systemd/system/{candidate_unit}.service");
    let live_unit = slot_unit_name(&cfg.service_name, plan.live_slot);

    // Refresh the shared proxy unit on every redeploy too (#2070), so a unit fix reaches hosts
    // provisioned earlier. Writing the unit is idempotent and restarts nothing; for kamal-proxy, a
    // changed unit restarts the proxy and re-registers the live upstream, so the routeless window
    // is about the restart (see `ProxyController::refresh_installed_ops`).
    //
    // The re-registered upstream is the live release on `plan.live_port`. That is correct because
    // `plan.public_port` is the port the live release was deployed under: across a `server.port`
    // change (#2073) the caller builds `plan` from the old installed port, and
    // `execute_public_port_rebind` moves the public port after the old release drains.
    //
    // The re-register carries `reregister_options`, the old release's own TLS and host (#2074), so
    // a rollback after a later failure leaves it on its own host and TLS. The candidate flip below
    // uses the controller's new `tls_host`.
    let mut ops = proxy.refresh_installed_ops(
        plan.public_port,
        &cfg.service_name,
        &loopback_upstream(plan.live_port),
        &proxy_unit_snapshot_path(release_id),
        reregister_options,
    );
    ops.push(DeployOp::Run(RemoteCommand::new(
        "prepare-dirs",
        format!(
            "mkdir -p {} {}",
            shell_quote(&release_dir),
            shell_quote(&shared_dir)
        ),
    )));
    // Keep the SQLite data file out of the release dir (#1909), before the migrate one-shot as on
    // the first-deploy path.
    ops.extend(sqlite_data_dir_guard_op(cfg).map(DeployOp::Run));
    ops.extend(sqlite_data_link_op(cfg, &release_dir).map(DeployOp::Run));
    ops.push(DeployOp::UploadFile {
        label: "upload-binary",
        local: binary_local.to_path_buf(),
        remote_path: remote_binary,
        mode: Some(0o755),
    });
    // Re-upload the config manifest(s) on every redeploy so the server's config matches the shipped
    // binary and rolls back with it (#1952).
    ops.extend(manifest_upload_ops(&release_dir, manifests));
    ops.extend([
        DeployOp::WriteFile {
            label: "write-env",
            contents: FileContents::Secret(env_file),
            remote_path: env_path,
            mode: Some(0o600),
        },
        DeployOp::WriteFile {
            label: "write-candidate-unit",
            contents: FileContents::Plain(unit.to_owned()),
            remote_path: candidate_unit_path,
            mode: Some(0o644),
        },
        DeployOp::Run(RemoteCommand::new(
            "daemon-reload",
            "systemctl daemon-reload",
        )),
        // `enable` persists across reboots; `restart`, unlike `enable --now`, relaunches an
        // already-active unit, so a candidate slot left running by drift loads the new unit and the
        // readiness gate never probes a stale process. `daemon-reload` ran above.
        DeployOp::Run(RemoteCommand::new(
            "start-candidate",
            format!(
                "systemctl enable {unit} && systemctl restart {unit}",
                unit = unit_service_word(&candidate_unit)
            ),
        )),
    ]);
    // Migrations run before the flip: `systemd-run --wait` returns the child's exit status, so a
    // failed migration stops `run_ops` with the old release still serving, and the candidate
    // teardown covers it. This is the one op a fleet parameterises (#1621): `MigrateStep::Skip`
    // omits only it, for hosts 2..N whose shared schema is already migrated. See [`MigrateStep`].
    if matches!(migrate, MigrateStep::Run) {
        ops.push(DeployOp::Run(release_migrate_command(cfg, &release_dir)));
    }
    // The migration creates the SQLite database on a first deploy, so the marker telling later
    // deploys it must exist is recorded here (#2589).
    ops.extend(sqlite_data_adopted_op(cfg).map(DeployOp::Run));
    ops.extend([
        DeployOp::Run(RemoteCommand::new(
            "readiness-gate",
            readiness_poll_shell(plan.candidate_port, cfg.readiness_timeout_secs),
        )),
        // The cutover: the proxy health-checks the candidate, swaps live traffic to it and drains
        // the old target. Reached only after a passing readiness gate.
        proxy.flip_op(&cfg.service_name, &loopback_upstream(plan.candidate_port)),
        // Commit the state markers in one SSH round-trip after the flip (#1938), so a failure
        // cannot leave the proxy on the new release while the markers describe the old one. It
        // records the replaced release (dir and live slot, read before they change) as the previous
        // release, repoints `current`, then records the new live slot. Each marker is written via
        // temp file plus `mv`, an atomic rename.
        DeployOp::Run(commit_markers_command(
            cfg,
            &release_dir,
            plan.candidate_slot,
            plan.candidate_port,
            PrevMarkerFallback {
                slot: plan.live_slot,
                port: plan.live_port,
            },
            LAST_DEPLOY_DEPLOYED,
        )),
        // Record the options this cutover registered (the controller's new `tls_host`, not
        // `reregister_options`) so the next redeploy preserves what this release serves behind
        // (#2074).
        DeployOp::Run(record_proxy_options(cfg, &proxy.proxy_service_options())),
        DeployOp::Run(RemoteCommand::new(
            "drain-old",
            format!("systemctl disable --now {}", unit_service_word(&live_unit)),
        )),
        DeployOp::Run(RemoteCommand::new(
            "prune",
            prune_releases_shell(
                &cfg.releases_dir(),
                &current,
                &previous_release_marker(cfg),
                cfg.keep_releases,
            ),
        )),
    ]);
    ops
}
