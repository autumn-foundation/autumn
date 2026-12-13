//! Artifact and plan generators.

use super::exec;
use super::resolved::ResolvedDeployConfig;
use super::resolved_fleet::DeployStep;

// ── Artifact / plan generators (pure) ────────────────────────────────────────

/// Render the systemd service unit that supervises the deployed app.
///
/// An autumn app compiled with `autumn build --embed` is a standalone server
/// binary (the generated Dockerfile launches it directly as
/// `CMD ["/usr/local/bin/<app>"]`, with no `serve` subcommand). The deploy flow
/// uploads that pre-built binary into a timestamped release dir fronted by the
/// `current` symlink, so the unit execs the deployed binary at
/// `{app_dir}/current/{app_name}` directly — it must NOT run
/// `autumn serve --release`, which would rebuild the project from source.
///
/// The unit restarts on failure, comes back after reboot
/// (`WantedBy=multi-user.target`), and sources secrets from an `EnvironmentFile`
/// so they are never inlined into the world-readable unit (AC-5).
#[must_use]
pub fn render_systemd_unit(cfg: &ResolvedDeployConfig) -> String {
    format!(
        "[Unit]\n\
         Description=Autumn application: {app}\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         User={user}\n\
         WorkingDirectory={current}\n\
         EnvironmentFile={env_file}\n\
         Environment=AUTUMN_MANIFEST_DIR={manifest_dir}\n\
         ExecStart={current}/{app}\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        app = cfg.app_name,
        user = cfg.user,
        current = cfg.current_symlink(),
        env_file = cfg.env_file(),
        // The loader reads autumn.toml from the active release (`current`), so the config
        // travels with the release (#1952). Non-secret: Environment=, not the 0600 env file.
        manifest_dir = cfg.current_symlink(),
    )
}

/// Render the systemd unit for a specific blue/green *slot* release (issue #1607,
/// Slice 2).
///
/// Unlike [`render_systemd_unit`] (which execs the `current` symlink), a slot unit
/// pins its own `release_dir` and binds a PRIVATE loopback `app_port`, so the blue
/// and green slots can run different releases side by side across a cutover while
/// the reverse proxy owns the public port. The unit is named
/// `{service}-{slot}.service` (see [`exec::slot_unit_name`]).
#[must_use]
pub fn render_app_unit(
    cfg: &ResolvedDeployConfig,
    release_dir: &str,
    app_port: u16,
    slot: &str,
) -> String {
    let unit = render_app_unit_base(cfg, release_dir, app_port, slot);
    // The role file is read after the shared env file, so the role wins, and a rollback runs
    // a release with the role it shipped with. `-` makes the file optional: a release
    // without one runs the configured role.
    let shared = format!("EnvironmentFile={}\n", cfg.env_file());
    unit.replacen(
        &shared,
        &format!("{shared}EnvironmentFile=-{}\n", role_env_path(release_dir)),
        1,
    )
}

/// The role file of a release: `AUTUMN_ROLE=<role>`.
pub(super) fn role_env_path(release_dir: &str) -> String {
    format!("{release_dir}/{ROLE_ENV_FILE}")
}

/// The name of the role file in a release dir.
pub(super) const ROLE_ENV_FILE: &str = "role.env";

/// Add the op that writes the role file of a group host. It goes after the
/// binary upload, so the release dir exists, and before the unit starts.
pub(super) fn push_role_env_op(
    ops: &mut Vec<exec::DeployOp>,
    release_dir: &str,
    role: Option<&str>,
) {
    let Some(role) = role else {
        return;
    };
    let op = exec::DeployOp::WriteFile {
        label: "write-role-env",
        contents: exec::FileContents::Plain(format!("AUTUMN_ROLE={role}\n")),
        remote_path: role_env_path(release_dir),
        mode: Some(0o644),
    };
    let at = ops
        .iter()
        .position(|op| op.label() == "upload-binary")
        .map_or(0, |i| i + 1);
    ops.insert(at, op);
}

/// [`render_app_unit`] without the role file.
pub(super) fn render_app_unit_base(
    cfg: &ResolvedDeployConfig,
    release_dir: &str,
    app_port: u16,
    slot: &str,
) -> String {
    format!(
        "[Unit]\n\
         Description=Autumn application: {app} ({slot})\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         User={user}\n\
         WorkingDirectory={release_dir}\n\
         EnvironmentFile={env_file}\n\
         Environment=AUTUMN_MANIFEST_DIR={manifest_dir}\n\
         Environment={maintenance_env}={maintenance_flag}\n\
         Environment=AUTUMN_SERVER__HOST=127.0.0.1\n\
         Environment=AUTUMN_SERVER__PORT={app_port}\n\
         ExecStart={release_dir}/{app}\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        app = cfg.app_name,
        user = cfg.user,
        env_file = cfg.env_file(),
        // The loader reads autumn.toml from this release dir (#1952), so a rollback that
        // re-renders this unit reads that release's own manifest. Non-secret: Environment=,
        // not the 0600 env file.
        manifest_dir = release_dir,
        // Keep the maintenance flag in the shared dir. Relative to `WorkingDirectory` (the
        // release dir), a cutover would drop an active flag and the blue and green slots
        // would not see each other's.
        maintenance_env = autumn_web::maintenance::MAINTENANCE_FLAG_FILE_ENV,
        maintenance_flag = cfg.maintenance_flag_file(),
    )
}

/// Build the ordered, zero-downtime deploy plan (AC-2/3/4).
///
/// The sequence encodes the framework's `/live`-`/ready`-drain contract:
/// migrations run *before* cutover (a failed migration leaves the old version
/// serving), the candidate must report `/ready` within the bounded window (else
/// roll back), traffic is handed over only after readiness, and the old release
/// is drained and pruned last.
///
/// **The candidate never binds the live `server.port`.** For the default TCP
/// serving config the running app binds `server.host:server.port`, so starting
/// the candidate on that same port while the old release is still serving would
/// fail with "address already in use" *before* the readiness gate could ever
/// run — the plan would not be executable. The candidate is therefore started on
/// a SEPARATE listener (a distinct port/socket from the live service), and a
/// later explicit handoff step switches live traffic to it.
///
/// **The concrete handoff mechanism is an open design decision for the execution
/// follow-up.** This slice emits a mechanism-neutral PLAN: the cutover is
/// described as a "reverse-proxy upstream swap or systemd socket-activation
/// handoff" without committing to either in code. Whatever is chosen, the plan
/// must never imply the candidate binds the live `server.port`.
#[must_use]
pub fn build_deploy_plan(cfg: &ResolvedDeployConfig) -> Vec<DeployStep> {
    let mut steps = vec![
        DeployStep::new(
            "build",
            "Build the embedded single-binary release locally (`autumn build --embed`)",
        ),
        // First: the install ops go at the head of the host's op vector, before the upload.
        DeployStep::new(
            "prepare-host",
            "Ensure the target has a working kamal-proxy — the FIRST thing that touches the \
             server. A host that already has one is untouched; a host that has none gets the \
             pinned build installed, which also installs (and leaves behind) any of `curl` \
             and a container runtime it is missing, and pulls the pinned proxy image from \
             Docker Hub. Decline with `[deploy] install_proxy = false`",
        ),
        DeployStep::new(
            "upload",
            format!(
                "Upload the binary to a new timestamped release dir under {}",
                cfg.releases_dir()
            ),
        ),
        DeployStep::new(
            "migrate",
            "Run pending migrations BEFORE the new release takes traffic — on a redeploy an \
             abort here leaves the current version serving; on a first deploy the release is \
             never started",
        ),
        DeployStep::new(
            "start-candidate",
            "Start the new release as a candidate on a SEPARATE listener (a distinct \
             port/socket from the live service) — it does NOT bind the live \
             `server.port`, so the old release keeps serving traffic uninterrupted",
        ),
        DeployStep::new(
            "readiness-gate",
            format!(
                "Poll the candidate's /ready on its separate listener within {}s — roll back on \
                 timeout",
                cfg.readiness_timeout_secs
            ),
        ),
        DeployStep::new(
            "cutover",
            format!(
                "Hand live traffic over to the candidate — reverse-proxy upstream swap or systemd \
                 socket-activation handoff (mechanism finalized in the execution slice) — then \
                 promote it by pointing the {} symlink at the new release",
                cfg.current_symlink(),
            ),
        ),
        DeployStep::new(
            "drain",
            "Drain and stop the previous release once traffic has moved to the candidate",
        ),
        DeployStep::new(
            "prune",
            format!(
                "Prune old releases, retaining the most recent {} — always keeping the releases \
                 the current symlink and previous-release marker point at (rollback targets)",
                cfg.keep_releases
            ),
        ),
    ];
    insert_sqlite_data_steps(cfg, &mut steps);
    steps
}

/// Add the `SQLite` data-file steps where the deploy runs them (#2589 item 5):
/// the data step before `upload`, and the marker after `migrate`.
pub(super) fn insert_sqlite_data_steps(cfg: &ResolvedDeployConfig, steps: &mut Vec<DeployStep>) {
    let data = if let Some(shared) = cfg.shared_sqlite_data_file() {
        let rel = cfg.relative_sqlite_data_file().unwrap_or_default();
        DeployStep::new(
            "link-data",
            format!(
                "Link the release's {rel} at the persistent {shared}. Refuses when {current}/{rel} \
                 is a real file or links elsewhere (a one-time adoption the refusal explains), or \
                 when {shared} is gone but {marker} records that it existed",
                current = cfg.current_symlink(),
                marker = cfg.sqlite_data_marker_file(),
            ),
        )
    } else if let Some(path) = cfg.persistent_sqlite_data_file() {
        DeployStep::new(
            "check-data-dir",
            format!(
                "Check on the host that {path} resolves outside {releases}, and create its \
                 directory when it is in {data}",
                releases = cfg.releases_dir(),
                data = cfg.shared_data_dir(),
            ),
        )
    } else {
        return;
    };
    let at = |label: &str, steps: &[DeployStep]| steps.iter().position(|s| s.label == label);
    if let Some(upload) = at("upload", steps) {
        steps.insert(upload, data);
    }
    if let Some(migrate) = at("migrate", steps) {
        steps.insert(
            migrate.saturating_add(1),
            DeployStep::new(
                "record-data-adopted",
                format!(
                    "Record {} once the database exists in {}, so a later missing volume is \
                     refused, not replaced with an empty database",
                    cfg.sqlite_data_marker_file(),
                    cfg.shared_data_dir()
                ),
            ),
        );
    }
}

/// Build the rollback plan, mirroring [`exec::rollback_ops`]'s actual sequence:
/// re-render the target slot's unit and `daemon-reload`, restart the previous
/// slot's unit, flip the proxy upstream back to it, record the release being
/// rolled back FROM as the new previous-release marker, repoint `current`, record
/// the live slot, re-probe `/ready`, and finally drain the slot the rollback
/// flipped traffic away from.
///
/// The order matters: the target unit is re-rendered from the persisted marker
/// (its dir + port) and `daemon-reload`ed FIRST so the restart never relaunches a
/// slot unit an earlier failed redeploy clobbered. The proxy flip is health-gated,
/// so the previous release's unit must be restarted and up *before* the flip can
/// pass, and the flip therefore precedes the `current` repoint. The former-live
/// slot is drained last, after the re-probe confirms the rolled-back release is
/// healthy.
#[must_use]
pub fn build_rollback_plan(cfg: &ResolvedDeployConfig) -> Vec<DeployStep> {
    vec![
        DeployStep::new(
            "write-target-unit",
            format!(
                "Re-render the previous release's {} slot unit from the persisted \
                 marker (its dir + port) so the restart never relaunches a slot unit \
                 an earlier failed redeploy left pointing at a removed candidate",
                cfg.service_name
            ),
        ),
        DeployStep::new(
            "daemon-reload",
            "Reload systemd so the restart below loads the freshly re-rendered unit",
        ),
        DeployStep::new(
            "restart-previous",
            format!(
                "Restart the previous release's {} slot unit so it is healthy \
                 before the proxy flips traffic back to it",
                cfg.service_name
            ),
        ),
        DeployStep::new(
            "proxy-flip",
            "Flip the reverse-proxy upstream back to the previous release \
             (health-gated on /ready before traffic moves)",
        ),
        DeployStep::new(
            "record-previous",
            "Record the release being rolled back FROM (its dir + former-live slot) \
             as the new previous-release marker so a subsequent rollback returns to it",
        ),
        DeployStep::new(
            "repoint",
            format!(
                "Point the {} symlink back at the previous release",
                cfg.current_symlink()
            ),
        ),
        DeployStep::new(
            "record-live-slot",
            "Record the previous slot as the live slot so the next deploy's mode \
             detection sees it serving",
        ),
        DeployStep::new(
            "readiness-gate",
            format!(
                "Re-probe /ready within {}s to confirm the rollback is healthy",
                cfg.readiness_timeout_secs
            ),
        ),
        DeployStep::new(
            "drain-rolled-back-slot",
            "Disable the slot that was live before the rollback (the one traffic \
             moved away from) so the next deploy sees it genuinely idle and starts \
             the new binary fresh",
        ),
    ]
}
