//! The pre-cutover migrate step.

use super::super::ResolvedDeployConfig;

use super::ops::RemoteCommand;
use super::proxy_readiness::LIVE_SLOT_REPAIR_LABEL;
use super::ssh::shell_quote;

/// Op labels that both per-host builders emit strictly BEFORE their `migrate` op.
///
/// A host whose deploy failed at one of these never reached its migration, so the
/// schema cannot have moved — which is what lets the fleet summary
/// (`fleet::schema_moved`) stop claiming "the migration that already ran was NOT
/// rolled back" for a rollout that died while uploading. Any label NOT listed here
/// is treated as "at or after the migration", so a new step defaults to the
/// conservative side.
///
/// The list is kept honest by `pre_migrate_labels_match_both_builders`, which
/// derives the true pre-`migrate` prefix from `first_deploy_ops` and `cutover_ops`
/// and asserts it against this constant — so adding, removing or moving an op
/// fails that test rather than silently making the summary lie.
pub const PRE_MIGRATE_LABELS: &[&str] = &[
    "install-proxy",
    "proxy-snapshot-unit",
    "proxy-write-unit",
    "proxy-install",
    "proxy-restart-if-changed",
    "prepare-dirs",
    // #1909: the SQLite data-file ops, emitted only for a SQLite app.
    "check-data-dir",
    "link-data",
    "upload-binary",
    "upload-config",
    "write-env",
    "write-unit",
    "write-candidate-unit",
    "link-current",
    "daemon-reload",
    "start-candidate",
    // Fixed labels `failed_step_label` reports for uploads; every upload on both paths precedes
    // `migrate`.
    "upload",
    "stage-local-file",
    // The driver puts the live-slot marker repair ahead of every builder op, like
    // `install-proxy`.
    LIVE_SLOT_REPAIR_LABEL,
    // The driver splices the MediaMTX binary install (#1974) ahead of the builder ops.
    super::super::media::MEDIA_INSTALL_BINARY_LABEL,
];

/// Whether a host that failed at `failed_step` had already run its migration.
///
/// Conservative by design: only a label this crate KNOWS runs before `migrate`
/// ([`PRE_MIGRATE_LABELS`]) proves the schema did not move. Anything else — the
/// `migrate` op itself, everything after it, and any label this list does not
/// recognise — counts as "it may have".
#[must_use]
pub fn failed_before_migrating(failed_step: &str) -> bool {
    PRE_MIGRATE_LABELS.contains(&failed_step)
}

/// Command that runs the uploaded release's pending migrations as a one-shot,
/// BEFORE cutover.
///
/// Uses `systemd-run --wait` so (a) the migration's exit status propagates (a
/// failure aborts the deploy before the flip — AC-3), and (b) secrets reach the
/// process via the systemd `EnvironmentFile`, never on the command line. The
/// `AUTUMN_MIGRATE=1` trigger is honored by the app runtime
/// (`AppBuilder::run` → `run_migrate_only_mode`), which applies pending embedded
/// migrations with the same locked applier a normal boot uses and exits without
/// starting the server.
///
/// It also mirrors the slot unit ([`super::super::render_app_unit`]) in two ways, so the
/// one-shot resolves everything exactly as the release it gates will:
///
/// * `AUTUMN_MANIFEST_DIR` = the release dir, so it loads the SAME uploaded
///   `autumn.toml` the release boots with (#1952). Without it the migration ran
///   against built-in defaults plus the env file, so a config-only database
///   topology — `[[database.shards]]`, a `primary_url` that lives only in the
///   manifest — was invisible to it and it could migrate a different set of targets
///   than the app then uses.
/// * `--working-directory` = the release dir, matching the unit's
///   `WorkingDirectory`. A transient `systemd-run` unit otherwise starts in the
///   manager's default directory (`/`), so a RELATIVE database URL — a supported
///   single-host `sqlite://./app.db`, say — resolved to a different file for the
///   migration than for the app, which would then start against an unmigrated
///   database.
pub(super) fn release_migrate_command(
    cfg: &ResolvedDeployConfig,
    release_dir: &str,
) -> RemoteCommand {
    let bin = format!("{release_dir}/{}", cfg.app_name);
    // Scope the transient unit to this release so overlapping deploys, or an uncollected unit from
    // a prior run, never hit "Unit already exists". The release id is the dir's last path
    // component.
    let release_id = release_dir.rsplit('/').next().unwrap_or(release_dir);
    RemoteCommand::new(
        "migrate",
        format!(
            "systemd-run --wait --collect --quiet --unit={unit} \
             --working-directory={workdir} --property=EnvironmentFile={env} \
             --setenv=AUTUMN_MIGRATE=1 --setenv=AUTUMN_MANIFEST_DIR={manifest} {bin}",
            unit = shell_quote(&format!("{}-migrate-{release_id}", cfg.service_name)),
            workdir = shell_quote(release_dir),
            env = shell_quote(&cfg.env_file()),
            manifest = shell_quote(release_dir),
            bin = shell_quote(&bin),
        ),
    )
}
