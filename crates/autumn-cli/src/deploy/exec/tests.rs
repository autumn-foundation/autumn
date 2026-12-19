mod cutover;
mod first_deploy;
mod proxy_options;
mod proxy_provisioning;
mod public_port_rebind;
mod rollback;
mod sqlite_data;

use std::path::{Path, PathBuf};

use super::super::proxy::ProxyController;
use super::super::ssh_ident::SshIdentError;
use super::super::{PreflightCheck, ResolvedDeployConfig};
use super::deploy_ops::{cutover_ops, first_deploy_ops};
use super::error::DeployExecError;
use super::execute::{TeardownKind, execute_first_deploy, execute_redeploy, execute_rollback};
use super::execute_teardown::execute_with_teardown;
use super::host_status::{
    HOST_STATUS_DELIM, HostStatusProbe, MAINTENANCE_ON_SENTINEL, MaintenanceFlagSource,
    MaintenanceStatus, live_maintenance_flag_shell, probe_host_status, probe_live_maintenance_flag,
};
use super::markers::record_proxy_options;
use super::migrate::{PRE_MIGRATE_LABELS, failed_before_migrating};
use super::ops::{DeployOp, FileContents, ManifestUpload, RemoteCommand, Secret};
use super::probe::{
    DeployMode, DeployProbe, InstalledProxyPort, NO_PROXY_UNIT_SENTINEL, ProxyOptionsMarker,
    ProxyServiceOptions, parse_installed_proxy_port, parse_proxy_options, probe_deploy_state,
    release_id_from_dir,
};
use super::proxy_readiness::{
    LIVE_SLOT_REPAIR_LABEL, ProxyProvisioning, ProxyReadiness, assess_proxy_readiness,
    live_slot_marker_repair_op, proxy_live_slot, proxy_live_target_port, reconcile_live_slot,
};
use super::public_port_rebind::{
    PublicPortRebindError, execute_public_port_rebind, public_port_rebind_ops,
};
use super::release_dir::{
    OldSlotState, ReleaseDirState, probe_release_dir, probe_rollback_target_dir, retry_drain_old,
};
use super::rollback_ops::{
    RollbackTarget, candidate_teardown_ops, first_deploy_teardown_ops, resolve_rollback_target,
    rollback_ops, rollback_teardown_ops,
};
use super::run::{run_ops, run_teardown};
use super::slots::{LastDeploy, MigrateStep, SLOT_BLUE, SLOT_GREEN, SlotPlan, slot_app_port};
use super::sqlite_data::{
    prune_releases_shell, sqlite_data_adopted_op, sqlite_data_dir_guard_op, sqlite_data_link_op,
};
use super::ssh::{SshTarget, scp_argv, shell_quote, ssh_argv};
use super::ssh_executor::{SshExecutor, check_remote_path};

use super::super::SqliteDataPlacement;
use super::test_support::{RecordedCall, RecordingExecutor};
use super::*;

fn resolved() -> ResolvedDeployConfig {
    ResolvedDeployConfig::resolve(
        &autumn_web::config::DeployConfig {
            host: Some("203.0.113.10".to_owned()),
            ..autumn_web::config::DeployConfig::default()
        },
        "myapp",
    )
    .expect("deploy config resolves")
}

/// [`resolved`] plus the #1909 `SQLite` data-file contract: a relative
/// `sqlite://app.db`, which is the shape that needs relocating.
fn resolved_sqlite() -> ResolvedDeployConfig {
    resolved().with_sqlite_data_placement(SqliteDataPlacement::Relative("app.db".to_owned()))
}

const RELEASE_ID: &str = "20260714T120000Z";
const RELEASE_DIR: &str = "/srv/autumn/myapp/releases/20260714T120000Z";

fn proxy() -> super::super::proxy::KamalProxyController {
    super::super::proxy::KamalProxyController::new(60)
}

/// First-deploy ops: initial release on the blue slot (loopback 3001) behind
/// the proxy on the public port 3000, carrying the pre-start migration
/// ([`MigrateStep::Run`] — what a single-host first deploy always does).
fn sample_ops(env: Secret) -> Vec<DeployOp> {
    sample_ops_with(env, MigrateStep::Run)
}

/// [`sample_ops`] with an explicit [`MigrateStep`], so the fleet's
/// skip-the-migrate-op parameterisation of the FIRST-deploy path is assertable
/// alongside the single-host `Run` sequence.
fn sample_ops_with(env: Secret, migrate: MigrateStep) -> Vec<DeployOp> {
    let cfg = resolved();
    let plan = SlotPlan::first(3000);
    let unit =
        super::super::render_app_unit(&cfg, RELEASE_DIR, plan.candidate_port, plan.candidate_slot);
    first_deploy_ops(
        &cfg,
        &proxy(),
        &unit,
        env,
        Path::new("/local/target/release/myapp"),
        &sample_manifests(),
        RELEASE_ID,
        &plan,
        migrate,
    )
}

/// A representative config-manifest set (base + a prod profile sibling) whose
/// local paths need not exist — op building never touches the filesystem.
fn sample_manifests() -> Vec<ManifestUpload> {
    vec![
        ManifestUpload {
            local: PathBuf::from("/local/autumn.toml"),
            remote_basename: "autumn.toml".to_owned(),
        },
        ManifestUpload {
            local: PathBuf::from("/local/autumn-prod.toml"),
            remote_basename: "autumn-prod.toml".to_owned(),
        },
    ]
}

/// Redeploy cutover ops: the live release is on blue, so the candidate takes
/// green (loopback 3002). The cutover re-registers the still-live OLD release at
/// the DERIVED live-slot port (`plan.live_port`, blue = 3001) — correct because
/// `plan.public_port` here IS the port the live release was actually deployed
/// under (#2073's `PublicPortMove` is the caller's job to resolve BEFORE
/// building this `plan`; this helper builds it already-resolved, as if
/// unchanged), so derived == actual.
fn sample_cutover_ops(env: Secret) -> Vec<DeployOp> {
    sample_cutover_ops_with(env, MigrateStep::Run)
}

/// [`sample_cutover_ops`] with an explicit [`MigrateStep`] (issue #1621), so the
/// fleet's skip-the-migrate-op parameterisation is assertable while every
/// existing exact-vector call site keeps building today's `Run` sequence.
fn sample_cutover_ops_with(env: Secret, migrate: MigrateStep) -> Vec<DeployOp> {
    let cfg = resolved();
    let plan = SlotPlan::redeploy(3000, SLOT_BLUE);
    let unit =
        super::super::render_app_unit(&cfg, RELEASE_DIR, plan.candidate_port, plan.candidate_slot);
    cutover_ops(
        &cfg,
        &proxy(),
        &unit,
        env,
        Path::new("/local/target/release/myapp"),
        &sample_manifests(),
        RELEASE_ID,
        &plan,
        // The default `proxy()` terminates no TLS, so the still-live old release's
        // preserved options are TLS-off (matching what it registered).
        &ProxyServiceOptions {
            tls: false,
            host: None,
        },
        migrate,
    )
}

// Helpers that more than one test module calls.

/// The candidate-teardown ops for the redeploy sample (candidate on green).
fn sample_teardown_ops() -> Vec<DeployOp> {
    let cfg = resolved();
    let plan = SlotPlan::redeploy(3000, SLOT_BLUE);
    candidate_teardown_ops(&cfg, RELEASE_ID, &plan)
}

/// A sample `kamal-proxy list` table serving `service` at `127.0.0.1:{port}`.
/// Mirrors the shape kamal-proxy prints: a header row then one row per service.
fn proxy_list_serving(service: &str, port: u16) -> String {
    format!(
        "Service   Host          Target            State    TLS\n\
             {service}     example.com   127.0.0.1:{port}   running  no\n"
    )
}

/// A compatible `kamal-proxy deploy --help` capture for the compat probe tests.
fn compatible_deploy_help() -> &'static str {
    "Usage:\n  kamal-proxy deploy SERVICE [flags]\n\nFlags:\n  \
         --target host:port\n  --health-check-path string\n  --host strings\n  \
         --tls\n  --deploy-timeout duration\n  --drain-timeout duration\n  \
         --force\n\
         ---autumn-kamal-proxy-remove-help---\
         Usage:\n  kamal-proxy remove SERVICE [flags]\n"
}
