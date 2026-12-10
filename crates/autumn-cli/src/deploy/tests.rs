use super::alerts::{
    alert_channels_for, apply_alert_env_overrides, build_drift_alert, build_fleet_halted_alert,
    declared_alert_config_in, deliver_alert, deploy_alert_channels_for_profile, fleet_halted,
};
use super::db_target::{
    StatusPort, declared_server_port_in, resolve_writable_db_url, sqlite_plan_note,
    status_public_port_with, with_sqlite_data_contract,
};
use super::entry::windows_deploy_refusal;
use super::fleet_refusals::{
    fleet_auto_migrate_warning, fleet_shared_backend_warning, refuse_media_fleet,
    refuse_sqlite_fleet, refuse_tls_fleet, writable_db_is_sqlite,
};
use super::graders::{
    DOCTOR_PREFLIGHT_GRADERS, PREFLIGHT_GRADERS, grade_database_url, grade_deploy_host_present,
    grade_migrate_check, grade_signing_secret, grade_ssh_reachability,
};
use super::maintenance::{maintenance_flag_body, run_fleet_maintenance_with};
use super::output::build_env_file;
use super::plan::{
    build_deploy_plan, build_rollback_plan, push_role_env_op, render_app_unit, render_systemd_unit,
};
use super::preflight_run::{
    collect_fleet_preflight, collect_preflight, collect_rollout_preflight, is_production_profile,
    preflight_label, refuse_if_preflight_failed, requires_database_pool,
};
use super::proxy::ProxyController;
use super::public_port::{
    refuse_unprovable_proxy_options, resolve_public_port_move, validate_public_port,
};
use super::release_files::{grade_group_roles, manifest_preflight_notice, manifest_uploads_in};
use super::resolved::{
    DEPLOY_NAME_MAX_LEN, ResolvedDeployConfig, canonicalize_deploy_profile, deploy_host_list,
    select_hosts, ssh_executor,
};
use super::resolved_fleet::{PreflightCheck, ResolvedFleet};
use super::rollback::{
    SSH_REACHABILITY_CHECK, blocking_rollback_failures, run_fleet_rollback_with,
};
use super::runtime_config::{ForcedProfileEnv, load_media_host_config_in};
use super::sqlite_data::{
    SqliteDataFile, classify_sqlite_data_file, grade_sqlite_data_persistence, lexically_normalized,
};
use super::status::{collect_fleet_status, fleet_status_json};
use super::types::{
    BAKE_FROZEN, BAKE_ROLLBACK_FAILED, BAKE_ROLLBACK_REFUSED, BAKE_ROLLED_BACK,
    DEPLOY_HOST_MISSING_DETAIL, DeployAction, DeployError, FleetHalt, MaintenanceOnArgs,
};
use super::up::{FleetDatabaseFacts, FleetUpInput, provisioning, resolve_bake_policy};
use super::up_with::run_up_with;
use autumn_web::alerts::Alert;
use autumn_web::alerts::AlertChannel;
use autumn_web::alerts::AlertCondition;
use autumn_web::config::AutumnConfig;
use autumn_web::config::DeployConfig;
use autumn_web::config::Env;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// The text of `deploy.rs` and its children, in their original order, with
/// this test file last, as it was when the tests lived in `deploy.rs`. Tests
/// that read the source search this, so a move between children keeps them
/// valid.
fn deploy_source() -> String {
    [
        include_str!("../deploy.rs"),
        include_str!("types.rs"),
        include_str!("resolved.rs"),
        include_str!("resolved_fleet.rs"),
        include_str!("graders.rs"),
        include_str!("plan.rs"),
        include_str!("entry.rs"),
        include_str!("runtime_config.rs"),
        include_str!("db_target.rs"),
        include_str!("sqlite_data.rs"),
        include_str!("preflight_run.rs"),
        include_str!("output.rs"),
        include_str!("release_files.rs"),
        include_str!("public_port.rs"),
        include_str!("fleet_refusals.rs"),
        include_str!("up.rs"),
        include_str!("up_with.rs"),
        include_str!("bake_compensate.rs"),
        include_str!("alerts.rs"),
        include_str!("rollback.rs"),
        include_str!("status.rs"),
        include_str!("maintenance.rs"),
        include_str!("tests.rs"),
    ]
    .concat()
}

// ── Tier 2 fail-fast on Windows (#1616) ────────────────────────────────
//
// Remote actions shell out to `ssh`/`sh`, and `up`, `rollback` and `maintenance` stage
// secrets through `exec::stage_temp_file`, whose `chmod 0600` is Unix-only. A native
// Windows deploy would write the env file without an owner-only mode, so those actions
// refuse up front. `check` and `plan` are local-only and run natively.

/// Every [`DeployAction`], for the completeness check below. The real gate
/// is the wildcard-free match in `reaches_a_remote_host` — a new variant
/// fails to compile until it is classified; this array only keeps the two
/// lists in this module honest about covering it.
const ALL_DEPLOY_ACTIONS: [DeployAction; 7] = [
    DeployAction::Check,
    DeployAction::Plan,
    DeployAction::Rollback,
    DeployAction::Up,
    DeployAction::Status,
    DeployAction::MaintenanceOn,
    DeployAction::MaintenanceOff,
];

/// The actions that open an SSH session to a remote host. These are the
/// Tier 2 surface: `up`/`rollback`/`maintenance` also stage secrets through
/// `exec::stage_temp_file`, whose `chmod 0600` is `#[cfg(unix)]`.
const REMOTE_ACTIONS: [DeployAction; 5] = [
    DeployAction::Up,
    DeployAction::Rollback,
    DeployAction::Status,
    DeployAction::MaintenanceOn,
    DeployAction::MaintenanceOff,
];

/// The actions that never touch a remote host: `plan` renders the unit from
/// `resolved` alone, and `check` grades config plus a portable
/// `TcpStream::connect_timeout` reachability probe.
const LOCAL_ACTIONS: [DeployAction; 2] = [DeployAction::Check, DeployAction::Plan];

#[test]
fn windows_deploys_are_refused_with_the_policy_message() {
    for action in REMOTE_ACTIONS {
        let refusal = windows_deploy_refusal("windows", action).expect("windows must be refused");
        assert!(refusal.contains("Tier 2 (WSL2)"), "{action:?}: {refusal}");
        assert!(
            refusal.contains(crate::platform::POLICY_DOC_URL),
            "{action:?}: {refusal}"
        );
    }
}

#[test]
fn the_locally_verifiable_spine_runs_natively_on_windows() {
    // `check` and `plan` run no ssh and stage no secrets. Refusing them would be a false
    // claim and would take away the only way to validate a deploy config on Windows.
    for action in LOCAL_ACTIONS {
        assert!(
            windows_deploy_refusal("windows", action).is_none(),
            "{action:?} is local-only and must run natively on Windows"
        );
    }
}

#[test]
fn unix_deploys_are_not_refused() {
    for action in REMOTE_ACTIONS.iter().chain(LOCAL_ACTIONS.iter()).copied() {
        assert!(
            windows_deploy_refusal("linux", action).is_none(),
            "{action:?}"
        );
        assert!(
            windows_deploy_refusal("macos", action).is_none(),
            "{action:?}"
        );
    }
}

#[test]
fn every_deploy_action_is_classified() {
    // A new `DeployAction` must be placed in one list or the other, so an added remote
    // action cannot default to "runs natively on Windows".
    let classified = REMOTE_ACTIONS.len() + LOCAL_ACTIONS.len();
    assert_eq!(
        classified,
        ALL_DEPLOY_ACTIONS.len(),
        "every DeployAction must be classified as remote or local"
    );
    for action in ALL_DEPLOY_ACTIONS {
        assert!(
            REMOTE_ACTIONS.contains(&action) || LOCAL_ACTIONS.contains(&action),
            "{action:?} is not classified"
        );
    }
}

#[test]
fn the_refusal_is_an_error_so_it_exits_non_zero() {
    // Fail *fast*: this must surface as an error the caller propagates,
    // never a warning printed before the deploy proceeds anyway.
    let err = DeployError::UnsupportedPlatform(
        windows_deploy_refusal("windows", DeployAction::Up).unwrap(),
    );
    assert!(err.to_string().contains("Tier 2 (WSL2)"));
}

#[test]
fn the_refusal_does_not_masquerade_as_a_config_failure() {
    // `DeployError::Config` renders as "failed to load configuration: …",
    // which would send the operator hunting through autumn.toml for a
    // problem that is not there.
    let err = DeployError::UnsupportedPlatform(
        windows_deploy_refusal("windows", DeployAction::Up).unwrap(),
    );
    assert!(
        !err.to_string().contains("failed to load configuration"),
        "{err}"
    );
}

use super::*;

fn resolved_defaults() -> ResolvedDeployConfig {
    ResolvedDeployConfig::resolve(&DeployConfig::default(), "myapp")
        .expect("deploy config resolves")
}

#[test]
fn public_port_443_is_rejected_as_a_proxy_https_collision() {
    // kamal-proxy always binds 443 for HTTPS, so a public port of 443 collides. The guard
    // is unconditional, not TLS-gated.
    let err = validate_public_port(443).expect_err("port 443 must be rejected");
    assert!(
        err.contains("443")
            && err.contains("HTTPS listener")
            && err.contains("proxy's HTTP listener"),
        "collision message must name 443/the HTTPS listener/the proxy HTTP port, got: {err}",
    );
    // A normal public port (the default 80, or any other) is accepted.
    assert!(validate_public_port(80).is_ok());
    assert!(validate_public_port(8080).is_ok());
}

#[test]
fn public_ports_whose_slots_reach_443_are_rejected() {
    // Blue/green slots bind `public+1`/`public+2`, so 441 (green slot → 443)
    // and 442 (blue slot → 443) collide with the proxy's always-bound HTTPS
    // listener just as 443 itself does. All three are rejected unconditionally.
    let green = validate_public_port(441).expect_err("441 (green slot=443) rejected");
    assert!(
        green.contains("green app slot") && green.contains("443"),
        "441 message must name the green slot landing on 443, got: {green}",
    );
    let blue = validate_public_port(442).expect_err("442 (blue slot=443) rejected");
    assert!(
        blue.contains("blue app slot") && blue.contains("443"),
        "442 message must name the blue slot landing on 443, got: {blue}",
    );
    assert!(validate_public_port(443).is_err());
    // A port outside {441, 442, 443} is accepted, with or without TLS.
    assert!(validate_public_port(440).is_ok());
    assert!(validate_public_port(444).is_ok());
    assert!(validate_public_port(8080).is_ok());
}

#[test]
fn tls_does_not_gate_the_public_port() {
    // Per-app TLS is served on kamal-proxy's always-bound 443 (TLS-ALPN-01), so TLS imposes
    // no public-port requirement. Only the 443 collision applies.
    assert!(validate_public_port(80).is_ok());
    assert!(validate_public_port(3000).is_ok());
    assert!(validate_public_port(8080).is_ok());
}

#[test]
fn redeploy_detects_a_concurrent_server_port_change() {
    // The installed proxy binds 80 and the redeploy asks for 8080: a `PublicPortMove`
    // naming both ports, not a refusal (#2073).
    let mv = resolve_public_port_move(&exec::InstalledProxyPort::Port(80), 8080)
        .expect("a changed server.port must resolve, not error")
        .expect("a changed server.port must be detected as a move");
    assert_eq!(mv.old_port, 80);
    assert_eq!(mv.new_port, 8080);
}

#[test]
fn redeploy_allows_an_unchanged_server_port() {
    // The installed `--http-port` equals the requested port, so there is no move.
    assert_eq!(
        resolve_public_port_move(&exec::InstalledProxyPort::Port(80), 80),
        Ok(None),
        "an unchanged-port redeploy must resolve to no move",
    );
    // Likewise with a matching non-default port.
    assert_eq!(
        resolve_public_port_move(&exec::InstalledProxyPort::Port(3000), 3000),
        Ok(None),
        "an unchanged non-default port must also resolve to no move",
    );
}

#[test]
fn redeploy_fails_closed_on_an_unreadable_installed_port() {
    // The installed `--http-port` is unreadable, so which port needs moving cannot be
    // proved: refuse rather than risk the restart rebinding the wrong port.
    let err = resolve_public_port_move(&exec::InstalledProxyPort::Unreadable, 80)
        .expect_err("an unreadable installed proxy port must fail closed");
    assert!(
        err.contains("could not be read"),
        "the fail-closed message must explain the unreadable unit: {err}",
    );
}

#[test]
fn redeploy_allows_when_no_proxy_unit_is_installed() {
    // No installed proxy unit is a first deploy: the unit is written fresh at the
    // requested port, so there is nothing to move.
    assert_eq!(
        resolve_public_port_move(&exec::InstalledProxyPort::Absent, 8080),
        Ok(None),
        "an absent installed proxy unit must resolve to no move",
    );
}

#[test]
fn redeploy_moves_the_public_port_after_the_cutover_drains_the_old_release() {
    // #2073: the proxy binds 80 and the config asks for `FLEET_PUBLIC_PORT` (3000). The
    // cutover plans against the old port (live blue = 81, candidate green = 82), and the
    // public-port move lands strictly after the old release drains.
    let fleet = fleet_of(&["web-a"]);
    let probe = "redeploy:blue\t81\n\
             ---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n"
        .to_owned();
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-a", "proxy-compat-probe", compatible_deploy_help())
        .script("web-a", "detect-current", probe)
        .script("web-a", "probe-release-dir", "absent");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a redeploy with a changed server.port succeeds (Option C)");

    let labels = recorder.run_labels_for("web-a");
    let drain = labels
        .iter()
        .position(|l| *l == "drain-old")
        .expect("the cutover drains the old release");
    // "proxy-restart-if-changed" runs twice: the cutover's durability refresh (a no-op on
    // the unchanged old port) and the public-port rebind. The op always runs; its shell
    // script decides whether to restart.
    let restarts: Vec<usize> = labels
        .iter()
        .enumerate()
        .filter(|(_, l)| **l == "proxy-restart-if-changed")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        restarts.len(),
        2,
        "one restart-if-changed from the cutover's own durability refresh, one \
             from the phase-4 public-port rebind: {labels:?}"
    );
    assert!(
        restarts[0] < drain,
        "the durability-refresh restart-if-changed runs at the HEAD of the \
             cutover, before the old release ever drains: {labels:?}"
    );
    assert!(
        restarts[1] > drain,
        "the public-port move must run strictly AFTER the old release drains: \
             {labels:?}"
    );

    // The rebind re-registers loopback 82, the candidate's port derived from the old
    // public port (80 + 2), under the new public port.
    let restart_shells: Vec<String> = recorder
        .calls_for("web-a")
        .iter()
        .filter_map(|c| match c {
            exec::test_support::RecordedCall::Run { label, shell }
                if *label == "proxy-restart-if-changed" =>
            {
                Some(shell.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(restart_shells.len(), 2);
    assert!(
        restart_shells[1].contains("--target '127.0.0.1:82'"),
        "phase 4 re-registers the candidate's OWN loopback port: {}",
        restart_shells[1],
    );
}

#[test]
fn a_public_port_rebind_failure_degrades_the_host_and_continues_the_rollout() {
    // web-a's public-port rebind fails once (the label's 2nd occurrence; the 1st is the
    // cutover's durability refresh), but the rollback to the old port succeeds. Traffic
    // stays healthy, so the rollout continues onto web-b.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let probe_a = "redeploy:blue\t81\n\
             ---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n"
        .to_owned();
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-a", "proxy-compat-probe", compatible_deploy_help())
        .script("web-a", "detect-current", probe_a)
        .script("web-a", "probe-release-dir", "absent")
        .fail_on_occurrence("web-a", "proxy-restart-if-changed", 2);
    let recorder = script_redeploy(recorder, "web-b");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a rolled-back port move degrades a host but never halts the rollout");

    let labels_a = recorder.run_labels_for("web-a");
    assert_eq!(
        labels_a
            .iter()
            .filter(|l| **l == "proxy-restart-if-changed")
            .count(),
        3,
        "one no-op from the cutover's own durability refresh, one FAILING phase-4 \
             forward attempt, one SUCCEEDING phase-4 rollback attempt: {labels_a:?}"
    );
    // The rollout continued past web-a's degradation onto web-b.
    assert!(
        recorder.run_labels_for("web-b").contains(&"drain-old"),
        "web-b must still be deployed after web-a degrades: {:?}",
        recorder.run_labels_for("web-b")
    );
}

#[test]
fn a_public_port_rebind_double_failure_halts_the_rollout_as_manual() {
    // web-a's public-port rebind fails and so does its rollback (occurrences 2 and 3;
    // occurrence 1, the cutover's durability refresh, succeeds). The public bind is
    // unknown, so the rollout halts before web-b and web-a is `Manual`, never `Degraded`.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let probe_a = "redeploy:blue\t81\n\
             ---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n"
        .to_owned();
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-a", "proxy-compat-probe", compatible_deploy_help())
        .script("web-a", "detect-current", probe_a)
        .script("web-a", "probe-release-dir", "absent")
        .fail_on_occurrence("web-a", "proxy-restart-if-changed", 2)
        .fail_on_occurrence("web-a", "proxy-restart-if-changed", 3);
    let recorder = script_redeploy(recorder, "web-b");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a doubly-failed port move must halt the rollout");

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_host, "web-a");
    assert_eq!(halt.failed_step, "public-port-rebind");
    assert_eq!(
        halt.manual,
        vec![("web-a".to_owned(), fleet::MANUAL_PUBLIC_PORT_UNKNOWN)],
        "web-a must be reported Manual (needs a human), never Degraded, which \
             would falsely claim traffic is fine"
    );
    assert!(
        halt.degraded.is_empty(),
        "web-a's unknown public bind must not be counted as a healthy degradation: \
             {:?}",
        halt.degraded,
    );
    // web-b was probed (every host is probed first) but never mutated.
    assert!(
        recorder
            .run_labels_for("web-b")
            .iter()
            .all(|l| READ_ONLY_PROBES.contains(l)),
        "web-b must not be mutated once the rollout halts at web-a: {:?}",
        recorder.run_labels_for("web-b")
    );
}

// --- proxy-options marker refuse / preserve decision (issue #2074) --------

#[test]
fn redeploy_fails_closed_on_an_unreadable_proxy_options_marker() {
    // The marker exists but does not parse, so the old release's TLS/host cannot be
    // preserved across the restart. Refuse before any op runs, with repair guidance.
    let err = refuse_unprovable_proxy_options(&exec::ProxyOptionsMarker::Unreadable)
        .expect_err("an unreadable proxy-options marker must fail closed");
    assert!(
        err.contains("proxy-options") && err.contains("unreadable"),
        "the fail-closed message must name the unreadable proxy-options marker: {err}",
    );
    assert!(
        err.contains("deploy.tls unchanged") && err.contains("#2074"),
        "the message must spell out the two-deploy repair and reference #2074: {err}",
    );
}

#[test]
fn redeploy_allows_an_absent_proxy_options_marker() {
    // A legacy host or first deploy has no marker. Refusing would block the first
    // redeploy of every existing host, so proceed: the deploy then writes the marker.
    assert!(
        refuse_unprovable_proxy_options(&exec::ProxyOptionsMarker::Absent).is_ok(),
        "an absent proxy-options marker must not trigger the refuse",
    );
}

#[test]
fn redeploy_allows_a_readable_proxy_options_marker() {
    // A readable marker is the preserve path and never refuses, whether or not its
    // options match the new config.
    let unchanged = exec::ProxyOptionsMarker::Options(exec::ProxyServiceOptions {
        tls: true,
        host: Some("app.example.com".to_owned()),
    });
    assert!(
        refuse_unprovable_proxy_options(&unchanged).is_ok(),
        "an unchanged readable marker must be allowed (preserve is a no-op)",
    );
    let changed = exec::ProxyOptionsMarker::Options(exec::ProxyServiceOptions {
        tls: false,
        host: None,
    });
    assert!(
        refuse_unprovable_proxy_options(&changed).is_ok(),
        "a readable marker whose options differ from the new config is still allowed \
             (the old options are preserved, not refused)",
    );
}

#[test]
fn resolve_fills_default_chain_from_project_name() {
    let resolved = resolved_defaults();
    assert_eq!(resolved.app_name, "myapp");
    assert_eq!(resolved.app_dir, "/srv/autumn/myapp");
    assert_eq!(resolved.service_name, "myapp");
    assert_eq!(resolved.user, "root");
    assert_eq!(resolved.ssh_port, 22);
    assert_eq!(resolved.readiness_timeout_secs, 60);
    assert_eq!(resolved.keep_releases, 3);
    assert_eq!(resolved.host, None);
    assert_eq!(resolved.profile, "prod");
    // TLS is opt-in: an absent `[deploy.tls]` table leaves it disabled.
    assert!(!resolved.tls_enabled);
    assert_eq!(resolved.tls_host, None);
}

#[test]
fn tls_absent_table_leaves_tls_disabled() {
    // No `[deploy.tls]` table: TLS off and no host, the plain HTTP behavior.
    let resolved = resolved_defaults();
    assert!(!resolved.tls_enabled);
    assert_eq!(resolved.tls_host, None);
}

#[test]
fn tls_enabled_with_host_resolves_tls_host() {
    let cfg = DeployConfig {
        tls: autumn_web::config::DeployTlsConfig {
            enabled: true,
            host: Some("app.example.com".to_owned()),
        },
        ..DeployConfig::default()
    };
    let resolved = ResolvedDeployConfig::resolve(&cfg, "myapp").expect("enabled + host resolves");
    assert!(resolved.tls_enabled);
    assert_eq!(resolved.tls_host.as_deref(), Some("app.example.com"));
}

#[test]
fn tls_enabled_without_host_is_a_resolve_error() {
    // Enabling TLS without a hostname cannot provision a certificate — a hard
    // resolve-time error, before any remote command runs.
    for host in [None, Some(String::new()), Some("   ".to_owned())] {
        let cfg = DeployConfig {
            tls: autumn_web::config::DeployTlsConfig {
                enabled: true,
                host,
            },
            ..DeployConfig::default()
        };
        let err = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .expect_err("enabled TLS without a host must be rejected");
        assert!(
            err.contains("[deploy.tls]") && err.contains("host"),
            "error should name the section and the missing key, got: {err}",
        );
    }
}

#[test]
fn host_preparation_is_on_by_default_and_declinable() {
    // The target-host precondition is a stock Ubuntu LTS with SSH (#1607), so host
    // preparation is on by default. Operators who provision the proxy opt out.
    assert!(
        resolved_defaults().install_proxy,
        "a bare `[deploy]` table must prepare the host"
    );
    assert_eq!(
        provisioning(&resolved_defaults()),
        exec::ProxyProvisioning::Auto
    );

    let declined = ResolvedDeployConfig::resolve(
        &DeployConfig {
            install_proxy: false,
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("declining host prep resolves");
    assert!(!declined.install_proxy);
    assert_eq!(provisioning(&declined), exec::ProxyProvisioning::Disabled);
}

// ── per-group roles ───────────────────────────────────────────

fn group_cfg(groups: &[(&str, &[&str])]) -> DeployConfig {
    DeployConfig {
        groups: groups
            .iter()
            .map(|(role, hosts)| autumn_web::config::DeployGroup {
                role: (*role).to_owned(),
                hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            })
            .collect(),
        ..DeployConfig::default()
    }
}

fn app_config(toml_text: &str) -> AutumnConfig {
    toml::from_str(toml_text).expect("app config parses")
}

#[test]
fn group_hosts_flatten_in_group_order() {
    let cfg = group_cfg(&[
        ("web", &["10.0.0.1", "10.0.0.2"]),
        ("worker", &["10.0.0.3"]),
    ]);
    assert_eq!(
        deploy_host_list(&cfg).unwrap(),
        ["10.0.0.1", "10.0.0.2", "10.0.0.3"]
    );
}

#[test]
fn group_hosts_refuse_hosts_and_a_shared_host() {
    let mixed = DeployConfig {
        hosts: vec!["10.0.0.9".to_owned()],
        ..group_cfg(&[("web", &["10.0.0.1"])])
    };
    let err = deploy_host_list(&mixed).unwrap_err();
    assert!(err.contains("mutually exclusive"), "{err}");
    let shared = group_cfg(&[("web", &["10.0.0.1"]), ("worker", &["10.0.0.1"])]);
    let err = deploy_host_list(&shared).unwrap_err();
    assert!(err.contains("more than once"), "{err}");
}

/// A value that `ssh` reads as an option. `ProxyCommand` runs it locally.
const OPTION_SHAPED: &str = "-oProxyCommand=touch /tmp/pwned";

#[test]
fn deploy_host_list_refuses_an_option_shaped_host() {
    for cfg in [
        DeployConfig {
            host: Some(format!(" {OPTION_SHAPED} ")),
            ..DeployConfig::default()
        },
        fleet_cfg(&["10.0.0.1", OPTION_SHAPED]),
        group_cfg(&[("web", &["10.0.0.1"]), ("worker", &[OPTION_SHAPED])]),
    ] {
        let err = deploy_host_list(&cfg).expect_err("an option-shaped host is refused");
        assert!(
            err.contains("`[deploy] host`") && err.contains(OPTION_SHAPED),
            "{err}"
        );
    }
}

#[test]
fn deploy_host_list_keeps_valid_targets() {
    let cfg = DeployConfig {
        user: "deploy_user".to_owned(),
        ..fleet_cfg(&["web-1.example.com", "203.0.113.10", "2001:db8::1"])
    };
    assert_eq!(
        deploy_host_list(&cfg).expect("valid targets"),
        ["web-1.example.com", "203.0.113.10", "2001:db8::1"]
    );
}

#[test]
fn ssh_executor_refuses_option_shaped_values_and_keeps_the_missing_host_error() {
    let good = ResolvedDeployConfig::resolve(
        &DeployConfig {
            host: Some("10.0.0.1".to_owned()),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("resolves");
    assert!(ssh_executor(&good).is_ok());

    for bad in [
        ResolvedDeployConfig {
            user: OPTION_SHAPED.to_owned(),
            ..good.clone()
        },
        ResolvedDeployConfig {
            host: Some(OPTION_SHAPED.to_owned()),
            ..good.clone()
        },
    ] {
        match ssh_executor(&bad) {
            Err(DeployError::Config(message)) => {
                assert!(message.contains(OPTION_SHAPED), "{message}");
            }
            other => panic!("expected a config error, got {other:?}"),
        }
    }

    let hostless = ResolvedDeployConfig { host: None, ..good };
    match ssh_executor(&hostless) {
        Err(DeployError::Config(message)) => assert_eq!(message, DEPLOY_HOST_MISSING_DETAIL),
        other => panic!("expected a config error, got {other:?}"),
    }
}

#[test]
fn each_fleet_host_gets_its_group_role() {
    let cfg = group_cfg(&[("web", &["10.0.0.1", "10.0.0.2"]), ("jobs", &["10.0.0.3"])]);
    let fleet = ResolvedFleet::resolve(&cfg, "myapp").unwrap();
    let roles: Vec<(Option<&str>, Option<&str>)> = fleet
        .hosts
        .iter()
        .map(|h| (h.host.as_deref(), h.role.as_deref()))
        .collect();
    assert_eq!(
        roles,
        [
            (Some("10.0.0.1"), Some("web")),
            (Some("10.0.0.2"), Some("web")),
            (Some("10.0.0.3"), Some("worker")),
        ]
    );
    let narrowed = ResolvedFleet::from_targets(&fleet.hosts[0], &["10.0.0.3".to_owned()]);
    assert_eq!(
        narrowed.hosts[0].role.as_deref(),
        Some("worker"),
        "--only keeps the role"
    );
}

#[test]
fn a_single_group_host_still_gets_its_role() {
    let cfg = group_cfg(&[("worker", &["10.0.0.3"])]);
    let fleet = ResolvedFleet::resolve(&cfg, "myapp").unwrap();
    assert!(fleet.is_single());
    assert_eq!(fleet.hosts[0].role.as_deref(), Some("worker"));
}

#[test]
fn hosts_without_groups_get_no_role() {
    let fleet = ResolvedFleet::resolve(&fleet_cfg(&["a", "b"]), "myapp").unwrap();
    assert!(fleet.hosts.iter().all(|h| h.role.is_none()));
}

#[test]
fn a_group_host_reads_its_role_from_the_release_dir() {
    let cfg = group_cfg(&[("worker", &["10.0.0.3"])]);
    let fleet = ResolvedFleet::resolve(&cfg, "myapp").unwrap();
    let release_dir = "/srv/autumn/myapp/releases/r2";
    let unit = render_app_unit(&fleet.hosts[0], release_dir, 3001, "blue");
    let shared = format!("EnvironmentFile={}\n", fleet.hosts[0].env_file());
    let role = "EnvironmentFile=-/srv/autumn/myapp/releases/r2/role.env\n";
    let at_shared = unit.find(&shared).expect("shared env file");
    let at_role = unit.find(role).expect("role file");
    assert!(at_shared < at_role, "the role file must win: {unit}");

    // A host with no group still reads the role file of its release, so a
    // rollback to a release from a grouped deploy keeps that role.
    let plain = ResolvedFleet::resolve(&fleet_cfg(&["a", "b"]), "myapp").unwrap();
    let plain_unit = render_app_unit(&plain.hosts[0], release_dir, 3001, "blue");
    assert!(plain_unit.contains(role), "{plain_unit}");
}

#[test]
fn the_role_file_is_written_after_the_binary_upload() {
    let cfg = group_cfg(&[("worker", &["10.0.0.3"])]);
    let fleet = ResolvedFleet::resolve(&cfg, "myapp").unwrap();
    let host = &fleet.hosts[0];
    let release_dir = "/srv/autumn/myapp/releases/r2";
    let unit = render_app_unit(host, release_dir, 3001, "blue");
    let mut ops = exec::first_deploy_ops(
        host,
        &proxy::KamalProxyController::new(60),
        &unit,
        exec::Secret::new("AUTUMN_ENV=prod\n"),
        Path::new("/local/myapp"),
        &[],
        "r2",
        &exec::SlotPlan::first(3000),
        exec::MigrateStep::Run,
    );
    let before = ops.len();
    push_role_env_op(&mut ops, release_dir, host.role.as_deref());
    assert_eq!(ops.len(), before + 1);
    let labels: Vec<&str> = ops.iter().map(exec::DeployOp::label).collect();
    let upload = labels.iter().position(|l| *l == "upload-binary").unwrap();
    assert_eq!(labels[upload + 1], "write-role-env", "{labels:?}");
    let start = labels
        .iter()
        .position(|l| l.contains("start"))
        .unwrap_or(labels.len());
    assert!(upload + 1 < start, "{labels:?}");
    match &ops[upload + 1] {
        exec::DeployOp::WriteFile {
            contents,
            remote_path,
            ..
        } => {
            assert_eq!(remote_path, "/srv/autumn/myapp/releases/r2/role.env");
            assert!(
                matches!(contents, exec::FileContents::Plain(t) if t == "AUTUMN_ROLE=worker\n")
            );
        }
        other => panic!("not a write: {other:?}"),
    }
    let mut plain = Vec::new();
    push_role_env_op(&mut plain, release_dir, None);
    assert!(plain.is_empty());
}

#[test]
fn group_roles_check_passes_declared_roles_on_a_shared_backend() {
    let config =
        app_config("[jobs]\nbackend = \"postgres\"\n[roles.critical]\nbase = \"worker\"\n");
    let cfg = group_cfg(&[("web", &["a"]), ("worker", &["b"]), ("critical", &["c"])]);
    let fleet = ResolvedFleet::resolve(&cfg, "myapp").unwrap();
    let check = grade_group_roles(&config, &fleet).expect("groups get a check");
    assert_eq!(check.name, "deploy_group_roles");
    assert!(check.passed, "{}", check.detail);
    assert!(check.detail.contains("web: a"), "{}", check.detail);
    assert!(check.detail.contains("critical: c"), "{}", check.detail);
}

#[test]
fn group_roles_check_refuses_an_undeclared_role() {
    let config = app_config("[jobs]\nbackend = \"postgres\"\n");
    let fleet = ResolvedFleet::resolve(&group_cfg(&[("critical", &["c"])]), "myapp").unwrap();
    let check = grade_group_roles(&config, &fleet).expect("groups get a check");
    assert!(!check.passed);
    assert!(check.detail.contains("critical"), "{}", check.detail);
    assert!(check.blocking());
}

#[test]
fn group_roles_check_refuses_a_split_role_on_the_local_backend() {
    let config = app_config("");
    let fleet = ResolvedFleet::resolve(&group_cfg(&[("web", &["a"]), ("worker", &["b"])]), "myapp")
        .unwrap();
    let check = grade_group_roles(&config, &fleet).expect("groups get a check");
    assert!(!check.passed);
    assert!(check.detail.contains("local"), "{}", check.detail);
}

#[test]
fn group_roles_check_refuses_a_split_role_on_in_memory_sqlite() {
    let config =
        app_config("[jobs]\nbackend = \"sqlite\"\n[database]\nprimary_url = \"sqlite::memory:\"\n");
    let fleet = ResolvedFleet::resolve(&group_cfg(&[("worker", &["b"])]), "myapp").unwrap();
    let check = grade_group_roles(&config, &fleet).expect("groups get a check");
    assert!(!check.passed);
    assert!(check.detail.contains("in-memory"), "{}", check.detail);
}

#[test]
fn group_roles_check_is_absent_without_groups() {
    let fleet = ResolvedFleet::resolve(&fleet_cfg(&["a", "b"]), "myapp").unwrap();
    assert!(grade_group_roles(&app_config(""), &fleet).is_none());
}

#[test]
fn fleet_preflight_carries_the_group_roles_check() {
    let config = app_config("");
    let fleet = ResolvedFleet::resolve(&group_cfg(&[("worker", &["b"])]), "myapp").unwrap();
    let checks = collect_rollout_preflight(&config, &fleet, 1);
    let check = checks
        .iter()
        .find(|c| c.name == "deploy_group_roles")
        .expect("the single-host path runs the check too");
    assert!(!check.passed, "worker on the local backend must fail");
    let rollback = collect_fleet_preflight(&config, &fleet, 1);
    assert!(
        !rollback.iter().any(|c| c.name == "deploy_group_roles"),
        "a rollback does not grade the working-tree roles"
    );
}

#[test]
fn plan_lists_each_host_with_its_role() {
    let fleet = ResolvedFleet::resolve(
        &group_cfg(&[("web", &["a", "b"]), ("worker", &["c"])]),
        "myapp",
    )
    .unwrap();
    let lines = fleet::fleet_role_lines(&fleet.hosts);
    assert!(
        lines.iter().any(|l| l.contains('a') && l.contains("web")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains('c') && l.contains("worker")),
        "{lines:?}"
    );
    let plain = ResolvedFleet::resolve(&fleet_cfg(&["a", "b"]), "myapp").unwrap();
    assert!(fleet::fleet_role_lines(&plain.hosts).is_empty());
}

// ── fleet host list (#1621) ───────────────────────────────────

/// A `[deploy]` config carrying only the fleet list, so the fleet tests read
/// as the TOML an operator would write.
fn fleet_cfg(hosts: &[&str]) -> DeployConfig {
    DeployConfig {
        hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
        ..DeployConfig::default()
    }
}

#[test]
fn fleet_resolve_keeps_declaration_order_as_the_rollout_order() {
    // The order of `[deploy] hosts` is the documented rollout order (#1621), so resolution
    // never sorts or reorders it.
    let fleet = ResolvedFleet::resolve(&fleet_cfg(&["web-3", "web-1", "web-2"]), "myapp")
        .expect("a well-formed fleet resolves");
    let hosts: Vec<Option<&str>> = fleet.hosts.iter().map(|h| h.host.as_deref()).collect();
    assert_eq!(
        hosts,
        vec![Some("web-3"), Some("web-1"), Some("web-2")],
        "fleet resolution must preserve declaration order, got: {hosts:?}"
    );
    assert!(
        !fleet.is_single(),
        "a 3-host fleet must not report as single-host, got: {:?}",
        fleet.hosts.len()
    );
}

#[test]
fn fleet_resolve_rejects_host_and_hosts_set_together_naming_both_keys() {
    // With both spellings set the rollout order is ambiguous: fail before any remote
    // command, naming both keys.
    let cfg = DeployConfig {
        host: Some("203.0.113.10".to_owned()),
        hosts: vec!["web-1.example.com".to_owned()],
        ..DeployConfig::default()
    };
    let err =
        ResolvedFleet::resolve(&cfg, "myapp").expect_err("host + hosts together must be rejected");
    assert!(
        err.contains("[deploy] host") && err.contains("[deploy] hosts"),
        "the mutual-exclusion error must name BOTH keys, got: {err}"
    );
    assert!(
        err.contains("#1621"),
        "fail-closed refusals cite the tracking issue, got: {err}"
    );
}

#[test]
fn fleet_resolve_rejects_a_blank_hosts_entry_naming_its_index() {
    // A blank entry would fail mid-rollout with hosts already cut over. The 0-based index
    // points the operator at the line.
    for (index, hosts) in [
        (0_usize, vec![String::new(), "web-2".to_owned()]),
        (1, vec!["web-1".to_owned(), "   ".to_owned()]),
        (
            2,
            vec!["web-1".to_owned(), "web-2".to_owned(), "\t".to_owned()],
        ),
    ] {
        let cfg = DeployConfig {
            hosts,
            ..DeployConfig::default()
        };
        let err = ResolvedFleet::resolve(&cfg, "myapp")
            .expect_err("a blank hosts entry must be rejected");
        assert!(
            err.contains("[deploy] hosts") && err.contains(&format!("{index}")),
            "the blank-entry error must name the key and the 0-based index {index}, got: {err}"
        );
    }
}

#[test]
fn fleet_resolve_rejects_duplicate_hosts_after_trimming_naming_the_value() {
    // Deploying one machine twice makes the second pass see its own new release as live
    // and corrupts the previous-release chain a rollback needs. Trim first so
    // `" web-1 "` matches `"web-1"`. DNS aliases are not detected.
    let cfg = fleet_cfg(&["web-1.example.com", "web-2", " web-1.example.com "]);
    let err = ResolvedFleet::resolve(&cfg, "myapp")
        .expect_err("a duplicate hosts entry must be rejected");
    assert!(
        err.contains("web-1.example.com"),
        "the duplicate error must name the repeated value, got: {err}"
    );
    assert!(
        err.contains("[deploy] hosts"),
        "the duplicate error must name the config key, got: {err}"
    );
}

#[test]
fn fleet_resolve_without_any_host_keeps_the_deploy_host_message() {
    // With neither key set, the missing-host text also names the fleet spelling. The
    // substring "[deploy] host" is asserted by `deploy_check_fails_fast_without_host`
    // and quoted in runbooks, so it must survive verbatim.
    let err = ResolvedFleet::resolve(&DeployConfig::default(), "myapp")
        .expect_err("no host and no hosts must be rejected");
    assert!(
        err.contains("[deploy] host"),
        "the missing-target error must keep the historical `[deploy] host` \
             substring, got: {err}"
    );
    assert!(
        err.contains("hosts"),
        "the missing-target error must also offer the fleet spelling, got: {err}"
    );

    // A blank scalar host is the same case as an absent one.
    let blank = DeployConfig {
        host: Some("   ".to_owned()),
        ..DeployConfig::default()
    };
    let blank_err = ResolvedFleet::resolve(&blank, "myapp")
        .expect_err("a blank host must be rejected like an absent one");
    assert!(
        blank_err.contains("[deploy] host"),
        "a blank host must report the missing-target message, got: {blank_err}"
    );
}

#[test]
fn single_entry_hosts_resolves_to_the_same_view_as_host() {
    // A one-entry `hosts` list resolves to the same value as the `host` config, so
    // everything downstream behaves identically.
    let single = DeployConfig {
        host: Some("203.0.113.10".to_owned()),
        app_name: Some("shop".to_owned()),
        user: "deploy".to_owned(),
        ssh_port: 2222,
        readiness_timeout_secs: 90,
        keep_releases: 5,
        profile: "staging".to_owned(),
        ..DeployConfig::default()
    };
    let fleet_cfg = DeployConfig {
        host: None,
        hosts: vec!["203.0.113.10".to_owned()],
        ..single.clone()
    };

    let expected = ResolvedDeployConfig::resolve(&single, "myapp").expect("single host resolves");
    let fleet = ResolvedFleet::resolve(&fleet_cfg, "myapp").expect("single-entry fleet resolves");
    assert!(
        fleet.is_single(),
        "a one-entry hosts list must report as single-host, got {} hosts",
        fleet.hosts.len()
    );
    assert_eq!(
        fleet.hosts[0], expected,
        "a one-entry `hosts` list must resolve to exactly the `host` view; \
             fleet: {:?}, single: {expected:?}",
        fleet.hosts[0]
    );
}

/// A minimal loaded config for the preflight graders — no DB, no migrations,
/// no secret — so the three project graders return stable, host-independent
/// results and the assertions below are about SCOPE, not grading.
fn preflight_config() -> AutumnConfig {
    AutumnConfig::default()
}

// ── SQLite data-file persistence (issue #1909) ─────────────────────────

fn deploy_cfg() -> ResolvedDeployConfig {
    ResolvedDeployConfig::resolve(
        &DeployConfig {
            host: Some("203.0.113.10".to_owned()),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("deploy config resolves")
}

#[test]
fn classify_sqlite_data_file_separates_relative_absolute_and_not_sqlite() {
    let cfg = deploy_cfg();
    // A relative path resolves against the slot unit's WorkingDirectory (the
    // release dir), so it is the case the deploy has to relocate.
    for relative in ["sqlite://app.db", "sqlite://./app.db", "sqlite:data/app.db"] {
        assert!(
            matches!(
                classify_sqlite_data_file(Some(relative), &cfg),
                SqliteDataFile::Relative(_)
            ),
            "{relative}"
        );
    }
    // Spellings that name the same file normalize to one `ln -s` target.
    for spelling in ["sqlite://./app.db", "sqlite://app.db"] {
        assert_eq!(
            classify_sqlite_data_file(Some(spelling), &cfg),
            SqliteDataFile::Relative("app.db".to_owned()),
            "{spelling}"
        );
    }
    for spelling in [
        "sqlite://data/app.db",
        "sqlite://data//app.db",
        "sqlite://data/./app.db",
        "sqlite://data/nested/../app.db",
    ] {
        assert_eq!(
            classify_sqlite_data_file(Some(spelling), &cfg),
            SqliteDataFile::Relative("data/app.db".to_owned()),
            "{spelling}"
        );
    }
    // A `file:` URI is percent-decoded, because that is what SQLite opens.
    assert_eq!(
        classify_sqlite_data_file(Some("file:app%20data.db?mode=rwc"), &cfg),
        SqliteDataFile::Relative("app data.db".to_owned())
    );
    // An absolute path outside the app dir already survives a deploy.
    assert_eq!(
        classify_sqlite_data_file(Some("sqlite:///var/lib/myapp/app.db"), &cfg),
        SqliteDataFile::Persistent("/var/lib/myapp/app.db".to_owned())
    );
    // …as does one the operator put in the deploy's own persistent dir.
    assert_eq!(
        classify_sqlite_data_file(Some("sqlite:///srv/autumn/myapp/shared/data/app.db"), &cfg),
        SqliteDataFile::Persistent("/srv/autumn/myapp/shared/data/app.db".to_owned())
    );
    // Postgres and an unconfigured URL are not this grader's business.
    for other in [Some("postgres://u:p@h/app"), Some("   "), None] {
        assert_eq!(
            classify_sqlite_data_file(other, &cfg),
            SqliteDataFile::NotSqlite,
            "{other:?}"
        );
    }
}

/// The deploy target is always a POSIX host, so path grading must not follow
/// the host this CLI runs on. `std::path` would: on Windows
/// `Path::new("/srv/app.db").is_absolute()` is false, so every absolute
/// target would be graded as a relative one and `autumn deploy check` from a
/// Windows workstation would misjudge the Linux host it deploys to.
#[test]
fn path_grading_uses_posix_rules_on_every_host() {
    assert_eq!(
        lexically_normalized("/srv/autumn/myapp/shared/../releases/r1/app.db"),
        "/srv/autumn/myapp/releases/r1/app.db"
    );
    assert_eq!(
        lexically_normalized("./data//nested/../app.db"),
        "data/app.db"
    );
    // POSIX resolves `/..` to `/`, so an absolute path cannot climb out. Returning `None`
    // would leave a real `app_dir` spelling ungradable, and a database under `releases/`
    // would then be graded durable.
    assert_eq!(
        lexically_normalized("/a/../.."),
        "/",
        "an absolute path cannot climb above the root"
    );
    assert_eq!(
        lexically_normalized("/../srv/autumn/myapp"),
        "/srv/autumn/myapp",
        "a leading `..` on an absolute path is dropped, as POSIX does"
    );
    assert_eq!(lexically_normalized("../app.db"), "../app.db");
    assert_eq!(lexically_normalized("."), "");
    // A leading `/` means absolute here, whatever the host says.
    assert!(
        lexically_normalized("/var/lib/app.db").starts_with('/'),
        "a POSIX absolute path must stay absolute"
    );
}

#[test]
fn classify_sqlite_data_file_refuses_what_a_deploy_cannot_keep() {
    let cfg = deploy_cfg();
    // In-memory: gone at the next restart, deploy or no deploy.
    let memory = classify_sqlite_data_file(Some("sqlite::memory:"), &cfg);
    let SqliteDataFile::Refused(detail) = memory else {
        panic!("an in-memory database must be refused, got {memory:?}");
    };
    assert!(detail.contains("IN-MEMORY"), "{detail}");

    // Anything the deploy manages is transient: `releases/` is pruned by retention, and
    // `current` is a symlink into it.
    for inside in [
        "sqlite:///srv/autumn/myapp/releases/20260714T120000Z/app.db",
        "sqlite:///srv/autumn/myapp/current/app.db",
        "sqlite:///srv/autumn/myapp/app.db",
    ] {
        let got = classify_sqlite_data_file(Some(inside), &cfg);
        let SqliteDataFile::Refused(detail) = got else {
            panic!("{inside} must be refused, got {got:?}");
        };
        assert!(
            detail.contains("/srv/autumn/myapp") && detail.contains("shared/data"),
            "the refusal must name the problem and the fix: {detail}"
        );
    }
    // …but a sibling path that merely SHARES the prefix is fine.
    assert!(matches!(
        classify_sqlite_data_file(Some("sqlite:///srv/autumn/myapp-staging/app.db"), &cfg),
        SqliteDataFile::Persistent(_)
    ));

    // `..` must be resolved BEFORE the containment check: this one reads as
    // `shared/` lexically but the kernel resolves it into `releases/`.
    let sneaky = classify_sqlite_data_file(
        Some("sqlite:///srv/autumn/myapp/shared/../releases/r1/app.db"),
        &cfg,
    );
    let SqliteDataFile::Refused(detail) = sneaky else {
        panic!("a path that resolves into releases/ must be refused, got {sneaky:?}");
    };
    assert!(
        detail.contains("/srv/autumn/myapp/releases/r1/app.db"),
        "the refusal must name the RESOLVED path: {detail}"
    );
    // The mirror image: a `..` that resolves back OUT of the app dir is fine,
    // and the normalized text is what the deploy uses.
    assert_eq!(
        classify_sqlite_data_file(
            Some("sqlite:///srv/autumn/myapp/../shared-data/app.db"),
            &cfg
        ),
        SqliteDataFile::Persistent("/srv/autumn/shared-data/app.db".to_owned())
    );
    // An absolute path cannot climb above the root: POSIX resolves
    // `/../../app.db` to `/app.db`, which is outside the app dir and so is
    // the operator's own file, left alone.
    assert_eq!(
        classify_sqlite_data_file(Some("sqlite:///../../app.db"), &cfg),
        SqliteDataFile::Persistent("/app.db".to_owned())
    );

    // A run of spaces mid-sentence means a `\\` continuation was dropped when
    // the message was written (same guard as `DeployError`'s own).
    for refused in [
        "sqlite::memory:",
        "sqlite:///srv/autumn/myapp/current/app.db",
        "sqlite://..",
    ] {
        if let SqliteDataFile::Refused(detail) = classify_sqlite_data_file(Some(refused), &cfg) {
            assert!(!detail.contains("   "), "{refused}: {detail}");
        }
    }

    // A relative path must name a FILE inside the release dir: `..` climbs out
    // of it, and a `.`-only path names the directory itself, which the link op
    // would then try to replace.
    for bad in [
        "sqlite://../../app.db",
        "sqlite://.",
        "sqlite://./",
        "sqlite://data/../..",
    ] {
        let got = classify_sqlite_data_file(Some(bad), &cfg);
        assert!(
            matches!(got, SqliteDataFile::Refused(_)),
            "{bad} must be refused, got {got:?}"
        );
    }
}

/// `[deploy] app_dir` can carry lexical aliases too. Comparing the raw
/// spelling would let a database sitting in the releases dir it resolves to
/// pass as durable, and release retention would then delete it.
/// `/..` is `/` in POSIX, so an `app_dir` spelled `/../srv/autumn/myapp`
/// names `/srv/autumn/myapp` and must grade exactly like it.
///
/// The normalizer used to return `None` for that spelling and the caller
/// `unwrap_or_default()`ed it, which skipped the containment check and fell
/// through to `Persistent` — calling a database in the releases dir durable
/// while release retention deletes it.
#[test]
fn an_app_dir_that_starts_above_root_still_grades_containment() {
    let aliased = ResolvedDeployConfig::resolve(
        &DeployConfig {
            host: Some("203.0.113.10".to_owned()),
            app_dir: Some("/../srv/autumn/myapp".to_owned()),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("resolves");
    // Inside the releases dir the alias resolves to: refused, not "durable".
    let inside = classify_sqlite_data_file(
        Some("sqlite:///srv/autumn/myapp/releases/r1/app.db"),
        &aliased,
    );
    assert!(
        matches!(inside, SqliteDataFile::Refused(_)),
        "a database in the releases dir must be refused, got: {inside:?}"
    );
    // The shared dir is still durable through the same alias.
    assert!(
        matches!(
            classify_sqlite_data_file(
                Some("sqlite:///srv/autumn/myapp/shared/data/app.db"),
                &aliased,
            ),
            SqliteDataFile::Persistent(_)
        ),
        "the shared dir must stay durable through the aliased app dir"
    );
    // And a path genuinely outside is still the operator's own.
    assert!(
        matches!(
            classify_sqlite_data_file(Some("sqlite:///var/lib/app.db"), &aliased),
            SqliteDataFile::Persistent(_)
        ),
        "a path outside the app dir is left alone"
    );
}

/// An app dir that cannot be graded must FAIL CLOSED. Grading it durable is
/// the dangerous direction: it is the answer that lets a deploy delete the
/// database it just called safe.
#[test]
fn an_ungradable_app_dir_refuses_rather_than_claiming_durability() {
    // `resolve` refuses a relative app_dir, so set it on the resolved config.
    let mut relative = ResolvedDeployConfig::resolve(
        &DeployConfig {
            host: Some("203.0.113.10".to_owned()),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("resolves");
    relative.app_dir = "srv/autumn/myapp".to_owned();
    let graded = classify_sqlite_data_file(
        Some("sqlite:///srv/autumn/myapp/releases/r1/app.db"),
        &relative,
    );
    assert!(
        matches!(graded, SqliteDataFile::Refused(_)),
        "a non-absolute app dir must refuse, never grade Persistent: {graded:?}"
    );
}

/// The release role file is written after the data link, so a database
/// with its name would be overwritten.
#[test]
fn classify_sqlite_data_file_refuses_the_role_file_name() {
    let cfg = deploy_cfg();
    for url in [
        "sqlite://role.env",
        "sqlite://./role.env",
        "sqlite://role.env/app.db",
    ] {
        let graded = classify_sqlite_data_file(Some(url), &cfg);
        let SqliteDataFile::Refused(detail) = graded else {
            panic!("{url} must be refused: {graded:?}");
        };
        assert!(detail.contains("role.env"), "{detail}");
    }
}

#[test]
fn classify_sqlite_data_file_normalizes_the_app_dir_as_well() {
    let aliased = ResolvedDeployConfig::resolve(
        &DeployConfig {
            host: Some("203.0.113.10".to_owned()),
            app_dir: Some("/srv/autumn/tmp/../myapp/".to_owned()),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("resolves");

    let inside = classify_sqlite_data_file(
        Some("sqlite:///srv/autumn/myapp/releases/r1/app.db"),
        &aliased,
    );
    let SqliteDataFile::Refused(detail) = inside else {
        panic!("a database in the resolved releases dir must be refused, got {inside:?}");
    };
    assert!(
        detail.contains("/srv/autumn/myapp"),
        "the refusal must name the RESOLVED app dir: {detail}"
    );
    // The deploy's own persistent dir still passes, aliased spelling or not.
    assert!(matches!(
        classify_sqlite_data_file(
            Some("sqlite:///srv/autumn/myapp/shared/data/app.db"),
            &aliased
        ),
        SqliteDataFile::Persistent(_)
    ));
    // …and a path genuinely outside it is still the operator's own.
    assert!(matches!(
        classify_sqlite_data_file(Some("sqlite:///var/lib/myapp/app.db"), &aliased),
        SqliteDataFile::Persistent(_)
    ));
}

/// A relative database whose path is also a file the deploy uploads into the
/// release dir is refused (#2589 item 11).
///
/// `link-data` runs before the uploads and `scp` writes THROUGH a symlink, so
/// the link is made first and the upload truncates the operator's database.
/// The migration then finds an ELF or a TOML file where the database was,
/// after the data is already gone. Preflight refuses it before any remote
/// command runs.
#[test]
fn classify_sqlite_data_file_refuses_a_collision_with_a_release_payload() {
    let cfg = deploy_cfg().with_release_payloads(vec!["prod.lock".to_owned()]);

    for (url, expected) in [
        // The app binary, uploaded at `<release>/<app_name>`.
        ("sqlite://myapp", "myapp binary"),
        // The manifest family, matched by shape: `autumn.toml` must be refused even
        // before the project has one, since adding one later would truncate it.
        ("sqlite://autumn.toml", "autumn.toml"),
        ("sqlite://autumn-prod.toml", "autumn-prod.toml"),
        ("sqlite://autumn-Production.toml", "autumn-Production.toml"),
        // Anything else this deploy uploads, such as a capacity contract with an
        // arbitrary configured name.
        ("sqlite://prod.lock", "prod.lock"),
    ] {
        let got = classify_sqlite_data_file(Some(url), &cfg);
        let SqliteDataFile::Refused(detail) = got else {
            panic!("{url} collides with a release payload but was graded {got:?}");
        };
        assert!(
            detail.contains(expected),
            "{url}: the refusal must name what it collides with: {detail}"
        );
    }

    // A normalized spelling collides just the same.
    assert!(matches!(
        classify_sqlite_data_file(Some("sqlite://./autumn.toml"), &cfg),
        SqliteDataFile::Refused(_)
    ));

    // Every payload is written FLAT in the release root, so a subdirectory
    // cannot collide — and that is the fix the refusal points the operator at.
    for safe in [
        "sqlite://app.db",
        "sqlite://data/myapp",
        "sqlite://data/autumn.toml",
        "sqlite://autumn.db",
        "sqlite://autumn-prod.db",
        // Not the manifest shape: no name between the prefix and the suffix.
        "sqlite://autumn-.toml",
    ] {
        assert!(
            matches!(
                classify_sqlite_data_file(Some(safe), &cfg),
                SqliteDataFile::Relative(_)
            ),
            "{safe} cannot collide with a release payload and must be kept"
        );
    }
}

/// The deploy owns `shared/` — only `shared/data` is the app's (#2589 round 18).
///
/// `shared/` survives a release swap, which is why it was allowed, but the
/// deploy writes its own state files there: `autumn.env` (the SECRET env
/// file), `live-slot`, `previous-release`, `proxy-options`, `last-deploy`,
/// the maintenance flag and the adoption marker. A database configured at one
/// of those paths passed every containment check and was then truncated by
/// the deploy step that writes it, before the migration ran.
///
/// Asserted as a CLOSED namespace rather than a list of reserved names: a
/// list would need revisiting every time a control file is added, which is
/// the failure mode this grader kept hitting.
#[test]
fn classify_sqlite_data_file_refuses_deploy_owned_paths_under_shared() {
    let cfg = deploy_cfg();
    for owned in [
        "sqlite:///srv/autumn/myapp/shared/autumn.env",
        "sqlite:///srv/autumn/myapp/shared/live-slot",
        "sqlite:///srv/autumn/myapp/shared/previous-release",
        "sqlite:///srv/autumn/myapp/shared/proxy-options",
        "sqlite:///srv/autumn/myapp/shared/last-deploy",
        "sqlite:///srv/autumn/myapp/shared/sqlite-data-adopted",
        // Any other name under `shared/` is refused without being listed.
        "sqlite:///srv/autumn/myapp/shared/some-future-state-file",
        "sqlite:///srv/autumn/myapp/shared/app.db",
    ] {
        let got = classify_sqlite_data_file(Some(owned), &cfg);
        let SqliteDataFile::Refused(detail) = got else {
            panic!("{owned} is a deploy-owned path but graded {got:?}");
        };
        assert!(
            detail.contains("/srv/autumn/myapp/shared/data"),
            "{owned}: the refusal must name where the database may live: {detail}"
        );
    }

    // `shared/data` itself, and anything under it, is still the app's.
    for ours in [
        "sqlite:///srv/autumn/myapp/shared/data/app.db",
        "sqlite:///srv/autumn/myapp/shared/data/nested/app.db",
    ] {
        assert!(
            matches!(
                classify_sqlite_data_file(Some(ours), &cfg),
                SqliteDataFile::Persistent(_)
            ),
            "{ours} must still be kept"
        );
    }
    // …and so is anything genuinely outside the app dir.
    assert!(matches!(
        classify_sqlite_data_file(Some("sqlite:///var/lib/myapp/app.db"), &cfg),
        SqliteDataFile::Persistent(_)
    ));
}

/// A payload as the FIRST path component, not only as the whole path
/// (#2589 round 18).
///
/// `scp <local> <release>/myapp` writes *into* `<release>/myapp` when a
/// directory is there. So `sqlite://myapp/myapp` has `link-data` create
/// `myapp/` and put the database link at `myapp/myapp` — exactly where the
/// upload lands, following the link and replacing the database with the
/// binary. The earlier rule returned `None` for every path containing `/`.
#[test]
fn classify_sqlite_data_file_refuses_a_payload_as_a_leading_component() {
    let cfg = deploy_cfg().with_release_payloads(vec!["prod.lock".to_owned()]);

    for url in [
        "sqlite://myapp/myapp",
        "sqlite://myapp/app.db",
        "sqlite://myapp/nested/app.db",
        "sqlite://autumn.toml/app.db",
        "sqlite://autumn-prod.toml/app.db",
        "sqlite://prod.lock/app.db",
        // The single-component case is just this rule with one segment.
        "sqlite://myapp",
        // And a spelling that normalizes onto one.
        "sqlite://./myapp/app.db",
    ] {
        assert!(
            matches!(
                classify_sqlite_data_file(Some(url), &cfg),
                SqliteDataFile::Refused(_)
            ),
            "{url}: a release payload as the leading component is written through"
        );
    }

    // A directory that is NOT a payload is still fine, at any depth.
    for safe in [
        "sqlite://data/app.db",
        "sqlite://data/myapp",
        "sqlite://data/autumn.toml",
        "sqlite://myapp.db",
    ] {
        assert!(
            matches!(
                classify_sqlite_data_file(Some(safe), &cfg),
                SqliteDataFile::Relative(_)
            ),
            "{safe} cannot collide and must be kept"
        );
    }
}

/// A relative `app_dir` is refused for a RELATIVE database too, not just an
/// absolute one (#2589 item 16).
///
/// The guard that decides containment for an absolute database also decides
/// the LINK TARGET for a relative one: `sqlite_data_link_op` points the
/// release at `{app_dir}/shared/data/<file>`, so a relative `app_dir` makes
/// that target resolve beneath the release directory instead of the SSH
/// working directory. The migration then opens a dangling link and the deploy
/// fails after it has already touched the host.
#[test]
fn classify_sqlite_data_file_refuses_a_relative_app_dir_on_both_branches() {
    // `resolve` refuses a relative app_dir, so set it on the resolved config.
    // The classifier keeps its own guard.
    let mut relative_dir = ResolvedDeployConfig::resolve(
        &DeployConfig {
            host: Some("203.0.113.10".to_owned()),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("resolves");
    relative_dir.app_dir = "myapp".to_owned();

    for url in [
        // An absolute database…
        "sqlite:///var/lib/myapp/app.db",
        // …and relative ones.
        "sqlite://app.db",
        "sqlite://data/app.db",
    ] {
        let got = classify_sqlite_data_file(Some(url), &relative_dir);
        let SqliteDataFile::Refused(detail) = got else {
            panic!("a relative app_dir makes {url} undecidable, but it graded {got:?}");
        };
        assert!(
            detail.contains("myapp") && detail.contains("absolute"),
            "{url}: the refusal must name the app dir and the fix: {detail}"
        );
    }

    // A Postgres app is unaffected: the app dir is never consulted.
    assert!(matches!(
        classify_sqlite_data_file(Some("postgres://localhost/app"), &relative_dir),
        SqliteDataFile::NotSqlite
    ));
}

/// A deploy addresses paths as text, so one it cannot render it cannot ship.
/// `file:app%FF.db` decodes to exactly such a name.
#[cfg(unix)]
#[test]
fn classify_sqlite_data_file_refuses_a_non_utf8_path() {
    let got = classify_sqlite_data_file(Some("file:app%FF.db"), &deploy_cfg());
    let SqliteDataFile::Refused(detail) = got else {
        panic!("a non-UTF-8 path must be refused, got {got:?}");
    };
    assert!(detail.contains("not valid UTF-8"), "{detail}");
}

#[test]
fn sqlite_data_persistence_grader_is_emitted_only_for_a_sqlite_app() {
    let cfg = deploy_cfg();

    // A non-SQLite deploy gets no `sqlite_data_file` row at all.
    assert!(grade_sqlite_data_persistence(Some("postgres://h/app"), &cfg).is_none());
    assert!(grade_sqlite_data_persistence(None, &cfg).is_none());

    let pass = grade_sqlite_data_persistence(Some("sqlite://app.db"), &cfg)
        .expect("a SQLite app is graded");
    assert_eq!(pass.name, "sqlite_data_file");
    assert!(pass.passed, "a relative path is kept, not refused");
    assert!(
        pass.detail.contains("/srv/autumn/myapp/shared/data/app.db"),
        "the pass must name where the file is kept: {}",
        pass.detail
    );

    for refused in [
        "sqlite::memory:",
        "sqlite:///srv/autumn/myapp/current/app.db",
    ] {
        let fail =
            grade_sqlite_data_persistence(Some(refused), &cfg).expect("a SQLite app is graded");
        assert!(!fail.passed, "{refused} must fail preflight");
    }
}

#[test]
fn preflight_scope_is_none_for_one_host_and_the_host_for_a_fleet() {
    // `scope` names which host a per-host grader graded without changing
    // `PreflightCheck::name`, which `doctor --json` exposes. It is `None` for a single
    // host so single-host `deploy check` output is unchanged by fleet support (#1621).
    let config = preflight_config();

    let one = ResolvedFleet::resolve(&fleet_cfg(&["web-1.example.test"]), "myapp")
        .expect("one-host fleet resolves");
    let checks = collect_fleet_preflight(&config, &one, 1);
    assert!(
        checks.iter().all(|check| check.scope.is_none()),
        "a single-host fleet must carry no scope (AC-1): {:?}",
        checks
            .iter()
            .map(|c| (c.name, &c.scope))
            .collect::<Vec<_>>()
    );

    let many = ResolvedFleet::resolve(
        &fleet_cfg(&["web-1.example.test", "web-2.example.test"]),
        "myapp",
    )
    .expect("two-host fleet resolves");
    let checks = collect_fleet_preflight(&config, &many, 2);
    let scoped: Vec<(&str, Option<&str>)> = checks
        .iter()
        .map(|check| (check.name, check.scope.as_deref()))
        .collect();
    assert_eq!(
        scoped
            .iter()
            .filter(|(name, _)| *name == "ssh_reachability")
            .map(|(_, scope)| *scope)
            .collect::<Vec<_>>(),
        vec![Some("web-1.example.test"), Some("web-2.example.test")],
        "each per-host grader must name its host, in rollout order: {scoped:?}"
    );
    // The project-wide graders grade the PROJECT, not a host, so they stay
    // unscoped even in a fleet — scoping them would imply they were run N times.
    assert!(
        scoped
            .iter()
            .filter(|(name, _)| *name != "ssh_reachability")
            .all(|(_, scope)| scope.is_none()),
        "project-wide graders must stay unscoped: {scoped:?}"
    );
}

#[test]
fn an_empty_fleet_still_fails_the_preflight_gate() {
    // #2274: callers abort on the failure count this returns. Zero checks for a hostless
    // fleet would report "0 failed" and let them reach `fleet.hosts[0]` and panic.
    // Resolved fleets always have a host, but `hosts` is a public field, so the gate
    // fails closed rather than trusting that.
    let empty = ResolvedFleet { hosts: vec![] };
    let checks = collect_fleet_preflight(&preflight_config(), &empty, 0);
    assert!(
        checks
            .iter()
            .any(|check| check.blocking() && check.detail.contains(DEPLOY_HOST_MISSING_DETAIL)),
        "a fleet with no target must fail the preflight gate, not return no checks: {:?}",
        checks
            .iter()
            .map(|c| (c.name, c.passed, &c.detail))
            .collect::<Vec<_>>()
    );
}

#[test]
fn no_fleet_preflight_grader_returns_deferred() {
    // `deploy_preflight_result` maps `deferred` to `CheckStatus::Fail` while
    // `report_preflight` treats it as a non-blocking warning, so a deferring fleet grader
    // would make `doctor --strict` fail a config `deploy check` passes. Fleet graders
    // pass or fail; only the single-host media graders defer.
    let config = preflight_config();
    for hosts in [
        vec!["web-1.example.test"],
        vec!["web-1.example.test", "web-2.example.test"],
        vec![
            "web-1.example.test",
            "web-2.example.test",
            "web-3.example.test",
        ],
    ] {
        let fleet = ResolvedFleet::resolve(&fleet_cfg(&hosts), "myapp").expect("fleet resolves");
        for check in collect_fleet_preflight(&config, &fleet, hosts.len()) {
            assert!(
                !check.deferred,
                "fleet grader `{}` must never defer (scope {:?}): {}",
                check.name, check.scope, check.detail
            );
        }
    }
}

#[test]
fn preflight_report_label_appends_the_scope_only_when_present() {
    // `✅ ssh_reachability (web-2): …`: the name stays the stable identifier and the host
    // follows in parentheses only when scoped.
    let plain = PreflightCheck::pass("ssh_reachability", "reachable");
    assert_eq!(preflight_label(&plain), "ssh_reachability");
    let scoped = plain.scoped(Some("web-2.example.test".to_owned()));
    assert_eq!(
        preflight_label(&scoped),
        "ssh_reachability (web-2.example.test)"
    );
    assert_eq!(
        scoped.name, "ssh_reachability",
        "the stable identifier must not absorb the host"
    );
}

#[test]
fn doctor_deploy_check_names_are_the_shared_grader_names_prefixed() {
    // doctor's `--json` deploy check names are `deploy check`'s grader list with a
    // `deploy_` prefix, so the two cannot drift.
    assert_eq!(
        PREFLIGHT_GRADERS.len(),
        DOCTOR_PREFLIGHT_GRADERS.len(),
        "the two lists must stay the same length"
    );
    for (grader, doctor_name) in PREFLIGHT_GRADERS.iter().zip(DOCTOR_PREFLIGHT_GRADERS) {
        assert_eq!(
            doctor_name,
            format!("deploy_{grader}"),
            "doctor's name for `{grader}` must be the prefixed grader name"
        );
    }
    // …and the list is exactly what a fleet preflight emits (the per-host grader
    // once per host, then the project graders once).
    let fleet = ResolvedFleet::resolve(
        &fleet_cfg(&["web-1.example.test", "web-2.example.test"]),
        "myapp",
    )
    .expect("fleet resolves");
    let emitted: Vec<&str> = collect_fleet_preflight(&preflight_config(), &fleet, 2)
        .iter()
        .map(|check| check.name)
        .collect();
    assert_eq!(
        emitted,
        vec![
            "ssh_reachability",
            "ssh_reachability",
            "signing_secret",
            "database_url",
            "migrate_check"
        ],
        "the fleet preflight emits the per-host grader once per host, then the \
             project graders once"
    );
    let mut distinct = emitted.clone();
    distinct.sort_unstable();
    distinct.dedup();
    let mut expected = PREFLIGHT_GRADERS.to_vec();
    expected.sort_unstable();
    assert_eq!(distinct, expected);
}

#[test]
fn fleet_resolve_trims_each_host_like_the_single_host_path() {
    // A stray space must not give a different SSH target under the two spellings.
    let padded = fleet_cfg(&["  203.0.113.10  "]);
    let fleet = ResolvedFleet::resolve(&padded, "myapp").expect("padded fleet resolves");
    let expected = ResolvedDeployConfig::resolve(
        &DeployConfig {
            host: Some("  203.0.113.10  ".to_owned()),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("padded single host resolves");
    assert_eq!(
        fleet.hosts[0], expected,
        "each fleet entry must be trimmed exactly like the scalar host, got: {:?}",
        fleet.hosts[0]
    );
}

#[test]
fn fleet_resolve_shares_the_single_host_defaults_and_tls_validation() {
    // A fleet resolves through `ResolvedDeployConfig::resolve`, so its defaults and the
    // TLS-requires-host rejection match a single host's.
    let fleet = ResolvedFleet::resolve(&fleet_cfg(&["web-1", "web-2"]), "myapp")
        .expect("a well-formed fleet resolves");
    for host in &fleet.hosts {
        assert_eq!(host.app_name, "myapp", "got: {host:?}");
        assert_eq!(host.app_dir, "/srv/autumn/myapp", "got: {host:?}");
        assert_eq!(host.service_name, "myapp", "got: {host:?}");
        assert_eq!(host.profile, "prod", "got: {host:?}");
    }

    // `[deploy.tls] enabled` without a host is rejected for a fleet exactly as
    // it is for a single server — before any host is touched.
    let cfg = DeployConfig {
        hosts: vec!["web-1".to_owned(), "web-2".to_owned()],
        tls: autumn_web::config::DeployTlsConfig {
            enabled: true,
            host: None,
        },
        ..DeployConfig::default()
    };
    let err = ResolvedFleet::resolve(&cfg, "myapp")
        .expect_err("enabled TLS without a host must be rejected for a fleet too");
    assert!(
        err.contains("[deploy.tls]") && err.contains("host"),
        "the fleet must reuse the single-host TLS rejection, got: {err}"
    );
}

#[test]
fn fleet_of_one_renders_todays_unit() {
    // The systemd unit that lands on the server must be byte-identical under both
    // spellings.
    let single = DeployConfig {
        host: Some("203.0.113.10".to_owned()),
        app_name: Some("shop".to_owned()),
        user: "deploy".to_owned(),
        ..DeployConfig::default()
    };
    let fleet_spelling = DeployConfig {
        host: None,
        hosts: vec!["203.0.113.10".to_owned()],
        ..single.clone()
    };

    let today = ResolvedDeployConfig::resolve(&single, "shop").expect("single host resolves");
    let fleet =
        ResolvedFleet::resolve(&fleet_spelling, "shop").expect("single-entry fleet resolves");

    let release_dir = "/srv/autumn/shop/releases/20240101120000";
    let today_unit = render_app_unit(&today, release_dir, 3001, "blue");
    let fleet_unit = render_app_unit(&fleet.hosts[0], release_dir, 3001, "blue");
    assert_eq!(
        fleet_unit, today_unit,
        "a one-entry fleet must render today's slot unit verbatim;\nfleet:\n{fleet_unit}\ntoday:\n{today_unit}"
    );

    // The `current`-symlink renderer stays in lockstep too.
    let today_service = render_systemd_unit(&today);
    let fleet_service = render_systemd_unit(&fleet.hosts[0]);
    assert_eq!(
        fleet_service, today_service,
        "a one-entry fleet must render today's service unit verbatim;\nfleet:\n{fleet_service}\ntoday:\n{today_service}"
    );
}

#[test]
fn build_env_file_sets_production_profile_by_default() {
    // Without `[deploy] profile`, the env file pins `prod` so the service never boots
    // under the `dev` fallback.
    let config = AutumnConfig::default();
    let resolved = ResolvedDeployConfig::resolve(&DeployConfig::default(), "myapp")
        .expect("deploy config resolves");
    let env_file = build_env_file(&config, &resolved);
    assert!(
        env_file.expose().lines().any(|l| l == "AUTUMN_ENV=prod"),
        "env file should pin AUTUMN_ENV=prod by default, got: {:?}",
        env_file.expose()
    );
}

#[test]
fn deploy_status_reads_its_probe_port_under_the_deploy_profile_without_validating() {
    // `deploy status` needs only `server.port`, so an unrelated invalid setting must not
    // abort it. The port still follows the loader's profile layering (base ←
    // `[profile.prod]` ← `autumn-prod.toml` ← env), or status probes the wrong port.
    use autumn_web::config::MockEnv;

    let dir = tempfile::TempDir::new().expect("temp project dir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\n\
             port = 8080\n\
             \n\
             [profile.prod.server]\n\
             port = 9090\n",
    )
    .expect("write autumn.toml");
    let dirs = vec![dir.path().to_path_buf()];

    // The profile's port wins; grading against 8080 would derive the wrong slot ports
    // and report a bogus proxy-port mismatch.
    assert_eq!(
        declared_server_port_in(&dirs, "prod", &MockEnv::new()),
        Some(9090),
    );
    // …and the alias spelling resolves the same file/section set.
    assert_eq!(
        declared_server_port_in(&dirs, "production", &MockEnv::new()),
        Some(9090),
    );
    // A different profile falls through to the base declaration.
    assert_eq!(
        declared_server_port_in(&dirs, "staging", &MockEnv::new()),
        Some(8080),
    );
    // `AUTUMN_SERVER__PORT` is the loader's highest layer, so it wins here too.
    assert_eq!(
        declared_server_port_in(
            &dirs,
            "prod",
            &MockEnv::new().with("AUTUMN_SERVER__PORT", "7070")
        ),
        Some(7070),
    );
    // The profile override file layers on top of the inline section, as in
    // `AutumnConfig::load_with_env`.
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[server]\nport = 9191\n",
    )
    .expect("write autumn-prod.toml");
    assert_eq!(
        declared_server_port_in(&dirs, "prod", &MockEnv::new()),
        Some(9191),
    );
    // Nothing declared → `None`; the caller substitutes the framework default.
    let empty = tempfile::TempDir::new().expect("temp dir");
    assert_eq!(
        declared_server_port_in(&[empty.path().to_path_buf()], "prod", &MockEnv::new()),
        None,
    );
}

#[test]
fn deploy_status_degrades_instead_of_aborting_on_an_unrelated_config_error() {
    // A config error under the deploy profile is reported, not fatal, and the probe
    // still uses the profile's declared port.
    let dir = tempfile::TempDir::new().expect("temp project dir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\nport = 8080\n\n[profile.prod.server]\nport = 9090\n",
    )
    .expect("write autumn.toml");
    let dirs = vec![dir.path().to_path_buf()];

    let degraded = status_public_port_with(
        &dirs,
        "prod",
        Err(DeployError::Config(
            "scheduler.max_concurrency must be greater than 0".to_owned(),
        )),
    )
    .expect("a read-only status must not abort on an unrelated config error");
    assert_eq!(degraded.port, 9090, "the PROFILE's declared port is used");
    assert!(
        degraded
            .degraded
            .as_deref()
            .is_some_and(|reason| reason.contains("scheduler.max_concurrency")),
        "the degradation must be reported, never silent: {:?}",
        degraded.degraded
    );

    // A config that validates supplies the port with no caveat.
    let ok = status_public_port_with(
        &dirs,
        "prod",
        Ok(AutumnConfig {
            server: autumn_web::config::ServerConfig {
                port: 4321,
                ..autumn_web::config::ServerConfig::default()
            },
            ..AutumnConfig::default()
        }),
    )
    .expect("a valid config resolves");
    assert_eq!(
        ok,
        StatusPort {
            port: 4321,
            degraded: None,
        },
    );
}

#[test]
fn build_env_file_honors_deploy_profile_override() {
    let config = AutumnConfig::default();
    let cfg = DeployConfig {
        profile: "staging".to_owned(),
        ..DeployConfig::default()
    };
    let resolved = ResolvedDeployConfig::resolve(&cfg, "myapp").expect("deploy config resolves");
    let env_file = build_env_file(&config, &resolved);
    assert!(
        env_file.expose().lines().any(|l| l == "AUTUMN_ENV=staging"),
        "env file should honor the [deploy] profile override, got: {:?}",
        env_file.expose()
    );
}

#[test]
fn runtime_config_loads_profile_scoped_prod_values_for_env_file_and_grading() {
    // `autumn deploy` loads its config under the deploy profile (default `prod`), so
    // values that live only under `[profile.prod]` are graded and uploaded instead of
    // the ambient dev values. This drives the same `ForcedProfileEnv` →
    // `AutumnConfig::load_with_env` path as `load_runtime_config`; `AUTUMN_MANIFEST_DIR`
    // points loading at the temp project without touching the process env or CWD.
    use autumn_web::config::MockEnv;

    let dir = tempfile::TempDir::new().expect("temp project dir");
    // Base values are weak placeholders; the strong secret and real DB URL live only
    // under `[profile.prod]`.
    let prod_secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let prod_db_url = "postgres://prod_user:prod_pw@proddb.internal/app";
    std::fs::write(
        dir.path().join("autumn.toml"),
        format!(
            "[deploy]\n\
                 host = \"deploy.example.test\"\n\
                 \n\
                 [database]\n\
                 primary_url = \"postgres://dev:dev@localhost/devapp\"\n\
                 \n\
                 [security.signing_secret]\n\
                 secret = \"changeme\"\n\
                 \n\
                 [profile.prod.database]\n\
                 primary_url = \"{prod_db_url}\"\n\
                 \n\
                 [profile.prod.security.signing_secret]\n\
                 secret = \"{prod_secret}\"\n"
        ),
    )
    .expect("write autumn.toml");

    // No host, so `ssh_reachability` fails without network I/O; only the signing-secret
    // grade is asserted.
    let resolved =
        ResolvedDeployConfig::resolve(&DeployConfig::default(), "demoapp").expect("resolves");
    assert_eq!(resolved.profile, "prod");

    let forced = ForcedProfileEnv {
        profile: resolved.profile.clone(),
        inner: MockEnv::new().with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap()),
    };
    let runtime_config =
        AutumnConfig::load_with_env(&forced).expect("load config under prod profile");

    let env_file = build_env_file(&runtime_config, &resolved);
    let body = env_file.expose();
    assert!(
        body.lines().any(|l| l == "AUTUMN_ENV=prod"),
        "env file must pin AUTUMN_ENV to the deploy profile, got: {body:?}"
    );
    assert!(
        body.lines()
            .any(|l| l == format!("AUTUMN_SECURITY__SIGNING_SECRET={prod_secret}")),
        "env file must carry the PROD signing secret, got: {body:?}"
    );
    assert!(
        body.lines()
            .any(|l| l == format!("AUTUMN_DATABASE__URL={prod_db_url}")),
        "env file must carry the PROD database URL, got: {body:?}"
    );
    assert!(
        !body.contains("changeme"),
        "env file must not ship the dev/base signing secret"
    );
    assert!(
        !body.contains("devapp"),
        "env file must not ship the dev/base database URL"
    );

    // Passing proves preflight graded the prod secret: the base `changeme` would fail.
    let signing = collect_preflight(&runtime_config, &resolved)
        .into_iter()
        .find(|c| c.name == "signing_secret")
        .expect("preflight includes a signing_secret check");
    assert!(
        signing.passed,
        "the strong PROD signing secret must pass preflight: {}",
        signing.detail
    );
}

#[test]
fn forced_profile_env_overrides_only_autumn_env() {
    use autumn_web::config::MockEnv;

    let forced = ForcedProfileEnv {
        profile: "prod".to_owned(),
        inner: MockEnv::new()
            .with("AUTUMN_ENV", "dev")
            .with("SOME_OTHER_KEY", "kept"),
    };
    assert_eq!(forced.var("AUTUMN_ENV").as_deref(), Ok("prod"));
    assert_eq!(forced.var("SOME_OTHER_KEY").as_deref(), Ok("kept"));
    assert!(forced.var("UNSET_KEY").is_err());
}

#[test]
fn forced_profile_env_honors_explicit_autumn_dotenv() {
    // `AUTUMN_DOTENV=1` is synthesized only when the inner env has no value: an
    // explicit `0`/`false` is the operator opting out of `.env.<profile>` loading.
    use autumn_web::config::MockEnv;

    let off = ForcedProfileEnv {
        profile: "prod".to_owned(),
        inner: MockEnv::new().with("AUTUMN_DOTENV", "0"),
    };
    assert_eq!(off.var("AUTUMN_DOTENV").as_deref(), Ok("0"));
    assert_eq!(off.var("AUTUMN_ENV").as_deref(), Ok("prod"));

    let unset = ForcedProfileEnv {
        profile: "prod".to_owned(),
        inner: MockEnv::new(),
    };
    assert_eq!(unset.var("AUTUMN_DOTENV").as_deref(), Ok("1"));

    let on = ForcedProfileEnv {
        profile: "prod".to_owned(),
        inner: MockEnv::new().with("AUTUMN_DOTENV", "true"),
    };
    assert_eq!(on.var("AUTUMN_DOTENV").as_deref(), Ok("true"));
}

#[test]
fn preflight_grades_signing_secret_against_resolved_deploy_profile() {
    // Preflight grades the signing secret under the deploy profile that the env file
    // pins, not the local `config.profile`. Otherwise a weak secret passes locally and
    // the service exits at boot under `prod`, after the deploy has touched the host.
    let find_signing = |checks: &[PreflightCheck]| {
        checks
            .iter()
            .find(|c| c.name == "signing_secret")
            .expect("preflight includes a signing_secret check")
            .clone()
    };

    // A weak secret on a dev box, where `config.profile` is non-production.
    let mut config = AutumnConfig::default();
    config.security.signing_secret.secret = Some("changeme".to_owned());
    assert!(
        !is_production_profile(config.profile.as_deref()),
        "guard: the local runtime profile is non-production in this test"
    );

    let prod_resolved =
        ResolvedDeployConfig::resolve(&DeployConfig::default(), "myapp").expect("resolves");
    assert_eq!(prod_resolved.profile, "prod");
    let prod_check = find_signing(&collect_preflight(&config, &prod_resolved));
    assert!(
        !prod_check.passed,
        "weak secret must fail preflight under the default (prod) deploy \
             profile: {}",
        prod_check.detail
    );
    // Never echo the secret value, even a known demo one.
    assert!(!prod_check.detail.contains("changeme"));

    // A non-production deploy profile is not held to the production strength rules.
    let staging_resolved = ResolvedDeployConfig::resolve(
        &DeployConfig {
            profile: "staging".to_owned(),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("deploy config resolves");
    let staging_check = find_signing(&collect_preflight(&config, &staging_resolved));
    assert!(
        staging_check.passed,
        "weak secret should pass preflight under a non-production deploy \
             profile: {}",
        staging_check.detail
    );
}

#[test]
fn resolve_preserves_raw_profile_alias_while_grading_normalized() {
    // The runtime folds `PROD`, `Production` and ` production ` to `prod`, but the
    // override-file lookup keys off the raw spelling (`production` prefers
    // `autumn-production.toml` over `autumn-prod.toml`). So `resolved.profile` keeps the
    // trimmed raw spelling, or precedence flips on hosts with both files. Grading
    // normalizes separately, so a weak secret fails under any alias.
    let find_signing = |checks: &[PreflightCheck]| {
        checks
            .iter()
            .find(|c| c.name == "signing_secret")
            .expect("preflight includes a signing_secret check")
            .clone()
    };

    let mut config = AutumnConfig::default();
    config.security.signing_secret.secret = Some("changeme".to_owned());

    // Non-canonical production spellings keep the trimmed raw spelling yet still grade
    // as production.
    for (raw, expected) in [
        ("PROD", "PROD"),
        ("Production", "Production"),
        (" production ", "production"),
    ] {
        let resolved = ResolvedDeployConfig::resolve(
            &DeployConfig {
                profile: raw.to_owned(),
                ..DeployConfig::default()
            },
            "myapp",
        )
        .expect("deploy config resolves");
        assert_eq!(
            resolved.profile, expected,
            "profile {raw:?} should preserve the trimmed raw spelling"
        );
        let expected_env = format!("AUTUMN_ENV={expected}");
        assert!(
            build_env_file(&config, &resolved)
                .expose()
                .lines()
                .any(|l| l == expected_env),
            "env file should pin {expected_env:?} for raw profile {raw:?}"
        );
        assert!(
            is_production_profile(Some(&canonicalize_deploy_profile(&resolved.profile))),
            "normalized profile must grade as production for raw profile {raw:?}"
        );
        let check = find_signing(&collect_preflight(&config, &resolved));
        assert!(
            !check.passed,
            "weak secret must fail preflight for production spelling {raw:?}: {}",
            check.detail
        );
        assert!(!check.detail.contains("changeme"));
    }

    // A custom profile is kept verbatim and is not held to production rules.
    let staging = ResolvedDeployConfig::resolve(
        &DeployConfig {
            profile: "staging".to_owned(),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("deploy config resolves");
    assert_eq!(staging.profile, "staging");
    assert!(!is_production_profile(Some(&staging.profile)));
    let staging_check = find_signing(&collect_preflight(&config, &staging));
    assert!(
        staging_check.passed,
        "weak secret should pass preflight under the custom `staging` profile: {}",
        staging_check.detail
    );
}

#[test]
fn resolve_honors_explicit_overrides() {
    let cfg = DeployConfig {
        host: Some("203.0.113.10".to_owned()),
        app_name: Some("web".to_owned()),
        app_dir: Some("/opt/web".to_owned()),
        service_name: Some("web-svc".to_owned()),
        ..DeployConfig::default()
    };
    let resolved = ResolvedDeployConfig::resolve(&cfg, "ignored").expect("deploy config resolves");
    assert_eq!(resolved.app_name, "web");
    assert_eq!(resolved.app_dir, "/opt/web");
    assert_eq!(resolved.service_name, "web-svc");
    assert_eq!(resolved.host.as_deref(), Some("203.0.113.10"));
}

#[test]
fn resolve_blank_overrides_fall_back_to_defaults() {
    let cfg = DeployConfig {
        app_name: Some("   ".to_owned()),
        app_dir: Some(String::new()),
        ..DeployConfig::default()
    };
    let resolved = ResolvedDeployConfig::resolve(&cfg, "fallback").expect("deploy config resolves");
    assert_eq!(resolved.app_name, "fallback");
    assert_eq!(resolved.app_dir, "/srv/autumn/fallback");
}

/// Values that a remote shell, `systemctl`, or a unit file can read as code.
const HOSTILE_NAMES: &[&str] = &[
    "x; touch /tmp/pwned",
    "x && id",
    "x|id",
    "$(id)",
    "`id`",
    "x\nExecStartPre=/bin/sh -c id",
    "x\rid",
    "-x",
    "--now",
    "a/b",
    "../etc",
    ".hidden",
    "a b",
    "a\tb",
    "a@b",
    "a'b",
    "a\"b",
    "a\\b",
    "a%b",
    "a:b",
    "a*",
    "naïve",
];

#[test]
fn resolve_rejects_a_hostile_service_name() {
    for hostile in HOSTILE_NAMES {
        let cfg = DeployConfig {
            service_name: Some((*hostile).to_owned()),
            ..DeployConfig::default()
        };
        let err = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .expect_err(&format!("service_name {hostile:?} must be refused"));
        assert!(err.contains("[deploy] service_name"), "{hostile:?}: {err}");
    }
}

#[test]
fn resolve_rejects_an_over_long_service_name() {
    let cfg = DeployConfig {
        service_name: Some("a".repeat(DEPLOY_NAME_MAX_LEN + 1)),
        ..DeployConfig::default()
    };
    let err = ResolvedDeployConfig::resolve(&cfg, "myapp").expect_err("too long");
    assert!(err.contains("[deploy] service_name"), "{err}");
    let at_cap = DeployConfig {
        service_name: Some("a".repeat(DEPLOY_NAME_MAX_LEN)),
        ..DeployConfig::default()
    };
    ResolvedDeployConfig::resolve(&at_cap, "myapp").expect("the cap itself is valid");
}

#[test]
fn resolve_accepts_plain_unit_names() {
    for name in ["myapp", "shop-web", "my_app.v2", "App2", "9lives", "_svc"] {
        let cfg = DeployConfig {
            service_name: Some(name.to_owned()),
            app_name: Some(name.to_owned()),
            ..DeployConfig::default()
        };
        let resolved = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .unwrap_or_else(|e| panic!("{name:?} must resolve: {e}"));
        assert_eq!(resolved.service_name, name);
        assert_eq!(resolved.app_name, name);
    }
}

#[test]
fn resolve_rejects_a_hostile_app_name() {
    for hostile in HOSTILE_NAMES {
        let cfg = DeployConfig {
            app_name: Some((*hostile).to_owned()),
            ..DeployConfig::default()
        };
        let err = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .expect_err(&format!("app_name {hostile:?} must be refused"));
        assert!(err.contains("[deploy] app_name"), "{hostile:?}: {err}");
    }
}

#[test]
fn resolve_rejects_a_hostile_project_name_that_the_app_name_inherits() {
    // The project name comes from `Cargo.toml` or the directory name.
    for hostile in HOSTILE_NAMES {
        let err = ResolvedDeployConfig::resolve(&DeployConfig::default(), hostile)
            .expect_err(&format!("project name {hostile:?} must be refused"));
        assert!(err.contains("[deploy] app_name"), "{hostile:?}: {err}");
    }
}

#[test]
fn resolve_rejects_a_hostile_project_name_even_with_an_explicit_service_name() {
    // The binary path and the unit `ExecStart=` use `app_name`.
    let cfg = DeployConfig {
        service_name: Some("myapp".to_owned()),
        ..DeployConfig::default()
    };
    let err = ResolvedDeployConfig::resolve(&cfg, "x;id").expect_err("must be refused");
    assert!(err.contains("[deploy] app_name"), "{err}");
}

#[test]
fn resolve_rejects_a_hostile_ssh_user() {
    for hostile in [
        "root\nExecStartPre=/bin/sh -c id",
        "-oProxyCommand=id",
        "a b",
        "a;b",
        "$(id)",
        "a%b",
        "",
    ] {
        let cfg = DeployConfig {
            user: hostile.to_owned(),
            ..DeployConfig::default()
        };
        let err = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .expect_err(&format!("user {hostile:?} must be refused"));
        assert!(err.contains("[deploy] user"), "{hostile:?}: {err}");
    }
}

#[test]
fn resolve_accepts_plain_ssh_users() {
    for user in [
        "root",
        "deploy",
        "_svc",
        "web-1",
        "j.doe",
        "jdoe@corp.example",
    ] {
        let cfg = DeployConfig {
            user: user.to_owned(),
            ..DeployConfig::default()
        };
        let resolved = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .unwrap_or_else(|e| panic!("{user:?} must resolve: {e}"));
        assert_eq!(resolved.user, user);
    }
}

#[test]
fn resolve_rejects_a_hostile_app_dir() {
    for hostile in [
        "/srv/x\nExecStartPre=/bin/sh -c id",
        "/srv/$(id)",
        "/srv/a b",
        "/srv/a;b",
        "/srv/`id`",
        "/srv/%h",
        "/srv/a'b",
        "/srv/~",
        "-rf",
        "apps/rel",
        "+/srv",
        "@srv",
    ] {
        let cfg = DeployConfig {
            app_dir: Some(hostile.to_owned()),
            ..DeployConfig::default()
        };
        let err = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .expect_err(&format!("app_dir {hostile:?} must be refused"));
        assert!(err.contains("[deploy] app_dir"), "{hostile:?}: {err}");
    }
}

#[test]
fn resolve_accepts_plain_app_dirs() {
    for dir in [
        "/srv/myapp",
        "/opt/web-1/app_v2.0",
        "/home/deploy/apps/shop",
        "/srv/a:b",
    ] {
        let cfg = DeployConfig {
            app_dir: Some(dir.to_owned()),
            ..DeployConfig::default()
        };
        let resolved = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .unwrap_or_else(|e| panic!("{dir:?} must resolve: {e}"));
        assert_eq!(resolved.app_dir, dir);
    }
}

#[test]
fn resolve_rejects_a_hostile_profile() {
    // The profile names an uploaded file and goes into the env file.
    for hostile in ["x;id", "a\nAUTUMN_X=1", "$(id)", "a/b", "-x"] {
        let cfg = DeployConfig {
            profile: hostile.to_owned(),
            ..DeployConfig::default()
        };
        let err = ResolvedDeployConfig::resolve(&cfg, "myapp")
            .expect_err(&format!("profile {hostile:?} must be refused"));
        assert!(err.contains("[deploy] profile"), "{hostile:?}: {err}");
    }
    for profile in ["prod", "staging", "QA", "eu-west.2", ""] {
        let cfg = DeployConfig {
            profile: profile.to_owned(),
            ..DeployConfig::default()
        };
        ResolvedDeployConfig::resolve(&cfg, "myapp")
            .unwrap_or_else(|e| panic!("{profile:?} must resolve: {e}"));
    }
}

#[test]
fn deploy_host_list_rejects_a_hostile_host() {
    // A local `ssh` config can put the host into a shell line (`%h`).
    for hostile in [
        "a$(id)",
        "-oProxyCommand=id",
        "a b",
        "a;b",
        "a\nb",
        "`id`",
        "a'b",
    ] {
        for cfg in [
            DeployConfig {
                host: Some(hostile.to_owned()),
                ..DeployConfig::default()
            },
            DeployConfig {
                hosts: vec!["10.0.0.1".to_owned(), hostile.to_owned()],
                ..DeployConfig::default()
            },
        ] {
            let err =
                deploy_host_list(&cfg).expect_err(&format!("host {hostile:?} must be refused"));
            assert!(err.contains("[deploy] host"), "{hostile:?}: {err}");
        }
    }
}

#[test]
fn deploy_host_list_accepts_plain_hosts() {
    for host in [
        "203.0.113.10",
        "web-1.example.com",
        "::1",
        "fe80::1%eth0",
        "db_1",
    ] {
        let cfg = DeployConfig {
            host: Some(host.to_owned()),
            ..DeployConfig::default()
        };
        assert_eq!(deploy_host_list(&cfg), Ok(vec![host.to_owned()]));
    }
}

#[test]
fn fleet_resolve_rejects_a_hostile_service_name() {
    let cfg = DeployConfig {
        hosts: vec!["10.0.0.1".to_owned(), "10.0.0.2".to_owned()],
        service_name: Some("x; id".to_owned()),
        ..DeployConfig::default()
    };
    let err = ResolvedFleet::resolve(&cfg, "myapp").expect_err("must be refused");
    assert!(err.contains("[deploy] service_name"), "{err}");
}

#[test]
fn systemd_unit_contains_service_paths_and_env_file() {
    let cfg = ResolvedDeployConfig::resolve(
        &DeployConfig {
            app_name: Some("shop".to_owned()),
            service_name: Some("shop-web".to_owned()),
            user: "deploy".to_owned(),
            ..DeployConfig::default()
        },
        "shop",
    )
    .expect("deploy config resolves");
    let unit = render_systemd_unit(&cfg);
    assert!(unit.contains("Description=Autumn application: shop"));
    assert!(unit.contains("User=deploy"));
    assert!(unit.contains("WorkingDirectory=/srv/autumn/shop/current"));
    // The unit runs the uploaded binary, not `autumn serve --release`, which would
    // rebuild from source.
    assert!(unit.contains("ExecStart=/srv/autumn/shop/current/shop"));
    assert!(!unit.contains("autumn serve --release"));
    assert!(unit.contains("Restart=on-failure"));
    assert!(unit.contains("WantedBy=multi-user.target"));
    // Secrets come from an EnvironmentFile, never inlined into the unit.
    assert!(unit.contains("EnvironmentFile=/srv/autumn/shop/shared/autumn.env"));
    assert!(!unit.contains("Environment=SECRET"));
    // #1952: config loads from `current`, where the active release's autumn.toml is.
    assert!(unit.contains("Environment=AUTUMN_MANIFEST_DIR=/srv/autumn/shop/current"));
}

#[test]
fn app_unit_points_the_maintenance_flag_at_the_shared_dir() {
    // The runtime's maintenance flag path is cwd-relative and the slot unit runs in the
    // release dir, so without this override a cutover would orphan the flag. `shared/`
    // survives cutovers, rollbacks and pruning, and both slots see it.
    let cfg = ResolvedDeployConfig::resolve(
        &DeployConfig {
            app_name: Some("shop".to_owned()),
            ..DeployConfig::default()
        },
        "shop",
    )
    .expect("deploy config resolves");
    let unit = render_app_unit(&cfg, "/srv/autumn/shop/releases/r1", 3001, "blue");
    assert!(
            unit.contains(
                "Environment=AUTUMN_MAINTENANCE_FLAG_FILE=/srv/autumn/shop/shared/autumn-maintenance.json"
            ),
            "slot unit must point the maintenance flag at the shared dir: {unit}"
        );
    assert!(
        !unit.contains("AUTUMN_MAINTENANCE_FLAG_FILE=/srv/autumn/shop/releases"),
        "the maintenance flag must not be release-scoped: {unit}"
    );
    // The unit's path is the one `deploy maintenance` writes to.
    assert!(unit.contains(&format!(
        "Environment=AUTUMN_MAINTENANCE_FLAG_FILE={}",
        cfg.maintenance_flag_file()
    )));
    // …and uses the framework's env-var and file names, not CLI-local copies.
    assert!(unit.contains(autumn_web::maintenance::MAINTENANCE_FLAG_FILE_ENV));
    assert!(
        cfg.maintenance_flag_file()
            .ends_with(autumn_web::maintenance::MAINTENANCE_FLAG_BASENAME)
    );
}

#[test]
fn app_unit_sets_manifest_dir_to_release_for_uploaded_config() {
    // #1952: the slot unit points AUTUMN_MANIFEST_DIR at its own release dir, so the app
    // reads the autumn.toml uploaded with its binary and a rollback reads that release's
    // own manifest. It is not secret, so it goes in `Environment=`, not the env file.
    let cfg = ResolvedDeployConfig::resolve(
        &DeployConfig {
            app_name: Some("shop".to_owned()),
            ..DeployConfig::default()
        },
        "shop",
    )
    .expect("deploy config resolves");
    let release_dir = "/srv/autumn/shop/releases/r1";
    let unit = render_app_unit(&cfg, release_dir, 3001, "blue");
    assert!(
        unit.contains(&format!("Environment=AUTUMN_MANIFEST_DIR={release_dir}")),
        "slot unit must set AUTUMN_MANIFEST_DIR to the release dir: {unit}"
    );
    assert!(unit.contains(&format!("WorkingDirectory={release_dir}")));
    // Secrets stay in the shared env file.
    assert!(unit.contains("EnvironmentFile=/srv/autumn/shop/shared/autumn.env"));
}

#[test]
fn render_systemd_unit_sets_manifest_dir_to_current_symlink() {
    // #1952: `render_systemd_unit` runs from the `current` symlink, so its manifest dir
    // is `current`, where the active release's manifest is.
    let cfg = ResolvedDeployConfig::resolve(
        &DeployConfig {
            app_name: Some("shop".to_owned()),
            ..DeployConfig::default()
        },
        "shop",
    )
    .expect("deploy config resolves");
    let unit = render_systemd_unit(&cfg);
    let current = cfg.current_symlink();
    assert!(
        unit.contains(&format!("Environment=AUTUMN_MANIFEST_DIR={current}")),
        "render_systemd_unit must set AUTUMN_MANIFEST_DIR to the current symlink: {unit}"
    );
    assert!(unit.contains(&format!("WorkingDirectory={current}")));
}

#[test]
fn manifest_uploads_base_only_when_no_profile_sibling() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\nport = 8080\n")
        .expect("write autumn.toml");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "prod");
    assert_eq!(uploads.len(), 1, "only autumn.toml is present");
    assert_eq!(uploads[0].remote_basename, "autumn.toml");
    assert_eq!(uploads[0].local, dir.path().join("autumn.toml"));
}

#[test]
fn manifest_uploads_include_the_configured_capacity_contract() {
    // Without the contract file, the remote load fails and admission control falls back
    // to unlimited (#1733).
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\ncapacity_contract = \"capacity.lock\"\n",
    )
    .expect("write base");
    std::fs::write(dir.path().join("capacity.lock"), "version = 1\n").expect("write contract");
    let dirs = vec![dir.path().to_path_buf()];

    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml", "capacity.lock"]);
}

#[test]
fn manifest_uploads_skip_a_capacity_contract_that_is_not_configured() {
    // A stray capacity.lock nobody points at is not part of the release.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(dir.path().join("capacity.lock"), "version = 1\n").expect("write contract");
    let dirs = vec![dir.path().to_path_buf()];

    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml"]);
}

#[test]
fn manifest_uploads_read_the_contract_from_an_inline_profile_overlay() {
    // The deployed runtime resolves a contract set only under `[profile.prod.server]`,
    // so it must ship too.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\n\n[profile.prod.server]\ncapacity_contract = \"capacity.lock\"\n",
    )
    .expect("write base");
    std::fs::write(dir.path().join("capacity.lock"), "version = 1\n").expect("write contract");
    let dirs = vec![dir.path().to_path_buf()];

    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml", "capacity.lock"]);
}

#[test]
fn manifest_uploads_read_the_contract_from_a_profile_only_manifest() {
    // With only `autumn-prod.toml`, the contract it names still ships.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[server]\ncapacity_contract = \"capacity.lock\"\n",
    )
    .expect("write sibling");
    std::fs::write(dir.path().join("capacity.lock"), "version = 1\n").expect("write contract");
    let dirs = vec![dir.path().to_path_buf()];

    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn-prod.toml", "capacity.lock"]);
}

#[test]
fn manifest_uploads_refuse_to_flatten_a_nested_contract_path() {
    // The release dir is flat but the config still names `contracts/prod.lock`, so
    // uploading it as `prod.lock` would not help. It is skipped with a warning.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\ncapacity_contract = \"contracts/prod.lock\"\n",
    )
    .expect("write base");
    std::fs::create_dir_all(dir.path().join("contracts")).expect("mkdir");
    std::fs::write(dir.path().join("contracts/prod.lock"), "version = 1\n")
        .expect("write contract");
    let dirs = vec![dir.path().to_path_buf()];

    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml"]);
}

#[test]
fn manifest_uploads_honour_a_profile_sibling_clearing_the_contract() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\ncapacity_contract = \"capacity.lock\"\n",
    )
    .expect("write base");
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[server]\ncapacity_contract = \"\"\n",
    )
    .expect("write sibling");
    std::fs::write(dir.path().join("capacity.lock"), "version = 1\n").expect("write contract");
    let dirs = vec![dir.path().to_path_buf()];

    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml", "autumn-prod.toml"]);
}

#[test]
fn manifest_uploads_include_profile_sibling_when_present() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(dir.path().join("autumn-prod.toml"), "[server]\n").expect("write sibling");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml", "autumn-prod.toml"]);
}

#[test]
fn manifest_uploads_normalize_production_to_canonical_sibling() {
    // The runtime's lookup for a raw `Production` is ["production", "prod"], so the
    // upload is `autumn-production.toml`, never `autumn-Production.toml`.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(dir.path().join("autumn-production.toml"), "[server]\n").expect("write sibling");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "Production");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml", "autumn-production.toml"]);
    assert!(
        !uploads
            .iter()
            .any(|u| u.remote_basename == "autumn-Production.toml"),
        "must not upload the raw-cased spelling"
    );
}

#[test]
fn manifest_uploads_check_canonical_profile_sibling() {
    // Raw `production` → ["production", "prod"]; with only `autumn-prod.toml`, it ships.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(dir.path().join("autumn-prod.toml"), "[server]\n").expect("write sibling");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "production");
    assert!(
        uploads
            .iter()
            .any(|u| u.remote_basename == "autumn-prod.toml"),
        "canonical prod sibling is uploaded for raw profile `production`"
    );
}

#[test]
fn manifest_uploads_raw_prod_prefers_prod_sibling_first() {
    // Raw `prod` → ["prod", "production"].
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(dir.path().join("autumn-prod.toml"), "[server]\n").expect("write sibling");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "prod");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml", "autumn-prod.toml"]);
}

#[test]
fn manifest_uploads_custom_profile_uses_verbatim_sibling() {
    // A custom profile has no aliases: raw `staging` → ["staging"].
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(dir.path().join("autumn-staging.toml"), "[server]\n").expect("write sibling");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "staging");
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    assert_eq!(names, vec!["autumn.toml", "autumn-staging.toml"]);
}

#[test]
fn manifest_uploads_first_lookup_name_wins_when_both_present() {
    // With both siblings present, the runtime's first lookup name wins, so the deploy
    // uploads what the host loads. Raw `production` → ["production", "prod"].
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(dir.path().join("autumn-production.toml"), "[server]\n")
        .expect("write production");
    std::fs::write(dir.path().join("autumn-prod.toml"), "[server]\n").expect("write prod");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "production");
    let siblings: Vec<&str> = uploads
        .iter()
        .map(|u| u.remote_basename.as_str())
        .filter(|n| n.starts_with("autumn-"))
        .collect();
    assert_eq!(
        siblings,
        vec!["autumn-production.toml"],
        "only the first-lookup-name sibling is uploaded, matching the runtime"
    );
}

#[test]
fn manifest_uploads_base_falls_back_to_cwd_dir() {
    // Mirrors the runtime's `find_config_file_named` per-file fallback to the CWD dir.
    let manifest_dir = tempfile::tempdir().expect("manifest dir");
    let cwd = tempfile::tempdir().expect("cwd dir");
    std::fs::write(cwd.path().join("autumn.toml"), "[server]\n").expect("write base");
    std::fs::write(cwd.path().join("autumn-prod.toml"), "[server]\n").expect("write sibling");
    let dirs = vec![manifest_dir.path().to_path_buf(), cwd.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "prod");
    assert_eq!(
        uploads.len(),
        2,
        "base + sibling picked up from the CWD fallback"
    );
    assert_eq!(uploads[0].remote_basename, "autumn.toml");
    assert_eq!(uploads[0].local, cwd.path().join("autumn.toml"));
    assert_eq!(uploads[1].remote_basename, "autumn-prod.toml");
    assert_eq!(uploads[1].local, cwd.path().join("autumn-prod.toml"));
}

#[test]
fn manifest_uploads_primary_dir_wins_over_fallback() {
    // The manifest dir wins over the CWD fallback, as in `find_config_file_named`.
    let manifest_dir = tempfile::tempdir().expect("manifest dir");
    let cwd = tempfile::tempdir().expect("cwd dir");
    std::fs::write(manifest_dir.path().join("autumn.toml"), "[server]\n").expect("primary");
    std::fs::write(cwd.path().join("autumn.toml"), "[server]\n").expect("fallback");
    let dirs = vec![manifest_dir.path().to_path_buf(), cwd.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "prod");
    assert_eq!(uploads[0].local, manifest_dir.path().join("autumn.toml"));
}

#[test]
fn manifest_uploads_empty_when_no_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dirs = vec![dir.path().to_path_buf()];
    let uploads = manifest_uploads_in(&dirs, "prod");
    assert!(uploads.is_empty(), "no autumn.toml → nothing to upload");
}

// ── Media config resolves under the deploy profile ───────────

#[test]
fn media_config_no_manifest_is_disabled_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dirs = vec![dir.path().to_path_buf()];
    let (cfg, bin) = load_media_host_config_in(&dirs, "prod").expect("loads");
    assert!(!cfg.enabled, "no autumn.toml → controller disabled");
    assert_eq!(bin, media::DEFAULT_FFMPEG_BIN);
}

#[test]
fn media_config_honors_inline_profile_section() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[media.ffmpeg]\nbin = \"/usr/bin/ffmpeg\"\n\
             [profile.prod.media.mediamtx]\nenabled = true\napi_port = 19997\n",
    )
    .expect("write base");
    let dirs = vec![dir.path().to_path_buf()];

    let (prod, _) = load_media_host_config_in(&dirs, "prod").expect("loads prod");
    assert!(prod.enabled, "prod profile enables media");
    assert_eq!(prod.api_port, 19997);

    let (dev, _) = load_media_host_config_in(&dirs, "dev").expect("loads dev");
    assert!(
        !dev.enabled,
        "dev has no profile media section → base default"
    );
}

#[test]
fn media_config_honors_profile_override_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\nport = 3000\n").expect("write base");
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[media.mediamtx]\nenabled = true\nrtmp_port = 11935\n",
    )
    .expect("write prod override");
    let dirs = vec![dir.path().to_path_buf()];

    let (prod, _) = load_media_host_config_in(&dirs, "prod").expect("loads prod");
    assert!(prod.enabled, "autumn-prod.toml enables media");
    assert_eq!(prod.rtmp_port, 11935);
}

#[test]
fn media_config_honors_profile_override_file_without_base_autumn_toml() {
    // The base `autumn.toml` is optional, as in `AutumnConfig::load_with_env`: media
    // enabled only in `autumn-prod.toml` must still be provisioned.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[media.mediamtx]\nenabled = true\nrtmp_port = 11935\n",
    )
    .expect("write prod override");
    let dirs = vec![dir.path().to_path_buf()];

    let (prod, _) = load_media_host_config_in(&dirs, "prod").expect("loads prod");
    assert!(
        prod.enabled,
        "profile-only media config is provisioned with no base autumn.toml"
    );
    assert_eq!(prod.rtmp_port, 11935);

    let (dev, _) = load_media_host_config_in(&dirs, "dev").expect("loads dev");
    assert!(!dev.enabled, "dev has no override file → disabled default");
}

#[test]
fn media_config_profile_layer_overrides_base_value() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[media.mediamtx]\nenabled = true\napi_port = 9997\n",
    )
    .expect("write base");
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[media.mediamtx]\napi_port = 29997\n",
    )
    .expect("write prod override");
    let dirs = vec![dir.path().to_path_buf()];

    let (prod, _) = load_media_host_config_in(&dirs, "prod").expect("loads prod");
    assert!(
        prod.enabled,
        "base enablement is preserved under deep merge"
    );
    assert_eq!(
        prod.api_port, 29997,
        "profile override wins over the base value"
    );
}

#[test]
fn media_config_base_only_when_profile_has_no_media_layer() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[media.mediamtx]\nenabled = true\napi_port = 9001\n",
    )
    .expect("write base");
    let dirs = vec![dir.path().to_path_buf()];

    let (prod, _) = load_media_host_config_in(&dirs, "prod").expect("loads prod");
    assert!(prod.enabled);
    assert_eq!(prod.api_port, 9001);
}

#[test]
fn media_config_fails_closed_on_invalid_value_in_active_profile_layer() {
    // An ill-typed value in the active profile layer aborts even with a valid base.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[media.mediamtx]\nenabled = true\n",
    )
    .expect("write base");
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[media.mediamtx]\napi_port = \"nope\"\n",
    )
    .expect("write bad prod override");
    let dirs = vec![dir.path().to_path_buf()];

    let err = load_media_host_config_in(&dirs, "prod").expect_err("must fail closed");
    assert!(
        matches!(err, DeployError::Config(_)),
        "invalid profile-layer media config aborts the deploy: {err:?}"
    );
}

#[test]
fn manifest_notice_warns_loudly_when_no_manifest() {
    let notice = manifest_preflight_notice(&[]);
    assert!(
        notice.contains("no autumn.toml") && notice.contains("built-in defaults"),
        "no-manifest notice must loudly warn about silent defaults: {notice}"
    );
}

#[test]
fn manifest_notice_confirms_uploaded_files() {
    let uploads = vec![
        exec::ManifestUpload {
            local: PathBuf::from("/x/autumn.toml"),
            remote_basename: "autumn.toml".to_owned(),
        },
        exec::ManifestUpload {
            local: PathBuf::from("/x/autumn-prod.toml"),
            remote_basename: "autumn-prod.toml".to_owned(),
        },
    ];
    let notice = manifest_preflight_notice(&uploads);
    assert!(notice.contains("autumn.toml"));
    assert!(notice.contains("autumn-prod.toml"));
    assert!(!notice.contains("no autumn.toml"));
}

/// #2589 item 5: `deploy plan` shows the `SQLite` data steps in the order the
/// real deploy runs them.
#[test]
fn deploy_plan_renders_the_sqlite_data_steps() {
    let labels = |url: &str| -> Vec<&'static str> {
        let mut config = AutumnConfig::default();
        config.database.url = Some(url.to_owned());
        let cfg = with_sqlite_data_contract(&resolved_defaults(), &config);
        build_deploy_plan(&cfg).iter().map(|s| s.label).collect()
    };
    let position = |labels: &[&str], label: &str| {
        labels
            .iter()
            .position(|l| *l == label)
            .unwrap_or_else(|| panic!("no {label} step: {labels:?}"))
    };

    let relative = labels("sqlite://app.db");
    assert!(position(&relative, "link-data") < position(&relative, "upload"));
    assert!(position(&relative, "migrate") < position(&relative, "record-data-adopted"));

    let absolute = labels("sqlite:///var/lib/myapp/app.db");
    assert!(position(&absolute, "check-data-dir") < position(&absolute, "upload"));
    assert!(!absolute.contains(&"link-data"), "{absolute:?}");

    let postgres = labels("postgres://db.example.com/app");
    for label in ["link-data", "check-data-dir", "record-data-adopted"] {
        assert!(!postgres.contains(&label), "{postgres:?}");
    }
}

/// #2589 item 5: a refused `SQLite` database is named in the plan.
#[test]
fn deploy_plan_names_a_refused_sqlite_database() {
    let mut config = AutumnConfig::default();
    config.database.url = Some("sqlite::memory:".to_owned());
    let note = sqlite_plan_note(&config, &resolved_defaults()).expect("a note");
    assert!(note.contains("IN-MEMORY"), "{note}");
    config.database.url = Some("sqlite://app.db".to_owned());
    assert_eq!(sqlite_plan_note(&config, &resolved_defaults()), None);
}

#[test]
fn deploy_plan_runs_migrations_before_cutover_with_bounded_readiness_gate() {
    let resolved = resolved_defaults();
    let plan = build_deploy_plan(&resolved);
    let labels: Vec<&str> = plan.iter().map(|s| s.label).collect();

    let migrate = labels
        .iter()
        .position(|&l| l == "migrate")
        .expect("migrate step");
    let candidate = labels
        .iter()
        .position(|&l| l == "start-candidate")
        .expect("start-candidate step");
    let readiness = labels
        .iter()
        .position(|&l| l == "readiness-gate")
        .expect("readiness-gate step");
    let cutover = labels
        .iter()
        .position(|&l| l == "cutover")
        .expect("cutover step");
    let drain = labels
        .iter()
        .position(|&l| l == "drain")
        .expect("drain step");

    assert!(
        migrate < readiness,
        "migrations must precede the readiness gate"
    );
    assert!(
        migrate < cutover,
        "migrations must precede cutover (a failed migration leaves the old version serving)"
    );
    assert!(readiness < cutover, "readiness gate must precede cutover");

    // The candidate must not bind the live `server.port`: the old release still holds it,
    // so it would fail with address-in-use before the readiness gate ran.
    let candidate_desc = &plan[candidate].description;
    let candidate_lc = candidate_desc.to_lowercase();
    assert!(
        candidate_lc.contains("separate") || candidate_lc.contains("distinct"),
        "candidate must start on a separate/distinct listener: {candidate_desc}"
    );
    assert!(
        candidate_lc.contains("does not bind") || candidate_lc.contains("not bind"),
        "candidate step must state it does NOT bind the live port: {candidate_desc}"
    );

    assert!(
        readiness < cutover,
        "handoff must follow the readiness gate"
    );
    assert!(
        cutover < drain,
        "traffic handoff must precede draining the old release"
    );
    let cutover_desc = &plan[cutover].description.to_lowercase();
    assert!(
        cutover_desc.contains("hand") || cutover_desc.contains("traffic"),
        "cutover must describe a traffic handoff: {}",
        plan[cutover].description
    );

    let gate = &plan[readiness].description;
    assert!(
        gate.contains("60s"),
        "readiness gate should be bounded: {gate}"
    );
    assert!(
        gate.to_lowercase().contains("roll back"),
        "gate should roll back on timeout: {gate}"
    );

    // The plan ends by pruning to `keep_releases` (3).
    assert_eq!(plan.last().expect("non-empty plan").label, "prune");
    assert!(plan.last().unwrap().description.contains('3'));
}

#[test]
fn rollback_plan_matches_rollback_ops_sequence() {
    let resolved = resolved_defaults();
    let plan = build_rollback_plan(&resolved);
    let labels: Vec<&str> = plan.iter().map(|s| s.label).collect();
    assert_eq!(
        labels,
        vec![
            "write-target-unit",
            "daemon-reload",
            "restart-previous",
            "proxy-flip",
            "record-previous",
            "repoint",
            "record-live-slot",
            "readiness-gate",
            "drain-rolled-back-slot",
        ],
        "printed rollback plan must match rollback_ops' execution order"
    );
    let pos = |l: &str| labels.iter().position(|&x| x == l).expect("step present");
    // Re-rendering the target unit before the restart keeps it from relaunching a slot
    // unit clobbered by an earlier failed redeploy.
    assert!(
        pos("write-target-unit") < pos("daemon-reload")
            && pos("daemon-reload") < pos("restart-previous"),
        "the target unit is re-rendered and daemon-reloaded before the restart"
    );
    assert!(
        pos("restart-previous") < pos("proxy-flip"),
        "previous unit must be up before the health-gated flip"
    );
    assert!(
        pos("proxy-flip") < pos("record-previous"),
        "flip must precede recording the previous-release marker"
    );
    assert!(
        pos("record-previous") < pos("repoint"),
        "the previous-release marker is recorded before `current` moves off it"
    );
    assert!(
        pos("proxy-flip") < pos("repoint"),
        "flip must precede the current-symlink repoint"
    );
    assert!(
        pos("restart-previous") < pos("readiness-gate"),
        "restart must precede the /ready re-probe"
    );
    assert!(
        pos("readiness-gate") < pos("drain-rolled-back-slot"),
        "the former-live slot is drained last, after the /ready re-probe"
    );
}

#[test]
fn fleet_plan_matches_fleet_ops_sequence() {
    // The printed fleet plan is descriptive and nothing ties it to `exec::cutover_ops`
    // at compile time, so this checks its three claims against the ops that run.
    let fleet = ResolvedFleet::resolve(&fleet_cfg(&["web-a", "web-b", "web-c"]), "myapp")
        .expect("a well-formed fleet resolves");
    let modes = [
        fleet::HostMode::Redeploy,
        fleet::HostMode::Redeploy,
        fleet::HostMode::Redeploy,
    ];
    let plan = fleet::plan_fleet(&fleet, &modes).expect("a well-formed fleet plans");

    // (1) Hosts roll out in declaration order.
    let hosts: Vec<String> = fleet
        .hosts
        .iter()
        .map(|h| h.host.clone().unwrap_or_default())
        .collect();
    let planned: Vec<String> = plan.hosts.iter().map(|h| h.host.clone()).collect();
    assert_eq!(
        planned, hosts,
        "the executable fleet plan must keep declaration order"
    );
    let rendered = fleet::fleet_plan_lines(&hosts).join("\n");
    let mut previous = 0usize;
    for host in &hosts {
        let at = rendered
            .find(host.as_str())
            .unwrap_or_else(|| panic!("{host} must be named in the plan:\n{rendered}"));
        assert!(
            at >= previous,
            "the printed fleet plan must list hosts in rollout order:\n{rendered}"
        );
        previous = at;
    }

    // (2) One `migrate` for the whole fleet, before the first cutover on any host.
    let flat = fleet::test_support::fleet_op_labels(&fleet, &plan);
    assert_eq!(
        flat.iter().filter(|l| **l == "migrate").count(),
        1,
        "the plan promises one migration; the ops must schedule one: {flat:?}"
    );
    assert_eq!(
        rendered
            .matches(fleet::FLEET_MIGRATE_PLACEMENT_NOTE)
            .count(),
        1,
        "the migrate placement is one fleet-wide note, not a per-host line:\n{rendered}"
    );
    let migrate = flat
        .iter()
        .position(|l| *l == "migrate")
        .expect("the fleet migrates");
    let boundary = flat
        .iter()
        .position(|l| *l == "proxy-flip" || *l == "proxy-route")
        .expect("the fleet cuts over");
    assert!(
        migrate < boundary,
        "the plan's `[migrate] < [cutover]` claim must hold in the real ops: \
             migrate at {migrate}, boundary at {boundary}, labels: {flat:?}"
    );

    // (3) Every printed step names a real op or is one of five mechanism-neutral labels:
    // `build` is local, `upload` runs as `upload-binary`, `cutover` as `proxy-flip`,
    // `drain` as `drain-old`, and `prepare-host` as `install-proxy`, which only runs on
    // a host with no proxy binary. Partitioning makes a new plan step fail here.
    let step_labels: Vec<&str> = build_deploy_plan(&fleet.hosts[0])
        .iter()
        .map(|s| s.label)
        .collect();
    let (executed, neutral): (Vec<&str>, Vec<&str>) =
        step_labels.iter().partition(|l| flat.contains(l));
    assert_eq!(
        executed,
        vec!["migrate", "start-candidate", "readiness-gate", "prune"],
        "these printed steps must name real executed ops: {step_labels:?} vs {flat:?}"
    );
    assert_eq!(
        neutral,
        vec!["build", "prepare-host", "upload", "cutover", "drain"],
        "only the documented mechanism-neutral plan labels may be absent from \
             the ops: {step_labels:?} vs {flat:?}"
    );
    assert_eq!(
        step_labels.last().copied(),
        Some("prune"),
        "the printed plan ends with prune"
    );
    assert_eq!(
        flat.last().copied(),
        Some("prune"),
        "the fleet's last host ends with prune: {flat:?}"
    );
}

#[test]
fn deploy_host_present_grader_is_offline_and_flags_missing_host() {
    let ok = grade_deploy_host_present(Some("203.0.113.10"));
    assert!(ok.passed);
    assert_eq!(ok.name, "deploy_host");

    let missing = grade_deploy_host_present(None);
    assert!(!missing.passed, "missing host must fail offline");
    assert_eq!(missing.name, "deploy_host");
    assert_eq!(missing.detail, DEPLOY_HOST_MISSING_DETAIL);
    assert!(missing.hint.unwrap().contains("[deploy] host"));

    let blank = grade_deploy_host_present(Some("   "));
    assert!(!blank.passed, "blank host must fail offline");
    assert_eq!(blank.detail, DEPLOY_HOST_MISSING_DETAIL);

    // The offline grader and the SSH probe report a missing host identically.
    let probe = grade_ssh_reachability(None, 22, Duration::from_millis(50));
    assert_eq!(probe.detail, missing.detail);
    assert_eq!(probe.hint, missing.hint);
}

#[test]
fn ssh_reachability_fails_fast_without_host() {
    let check = grade_ssh_reachability(None, 22, Duration::from_millis(50));
    assert!(!check.passed);
    assert_eq!(check.name, "ssh_reachability");
    assert!(check.hint.unwrap().contains("[deploy] host"));

    let blank = grade_ssh_reachability(Some("   "), 22, Duration::from_millis(50));
    assert!(!blank.passed);
}

#[test]
fn ssh_reachability_fails_when_all_addresses_unreachable() {
    // A literal loopback IP avoids DNS; port 1 is privileged and never bound in tests,
    // so the connect is refused.
    let check = grade_ssh_reachability(Some("127.0.0.1"), 1, Duration::from_millis(100));
    assert!(!check.passed, "closed port should fail: {}", check.detail);
    assert_eq!(check.name, "ssh_reachability");
    assert!(check.detail.contains("cannot reach"));
}

#[test]
fn signing_secret_grader_never_echoes_value() {
    let present = grade_signing_secret(Some("super-secret-value"), &[], false);
    assert!(present.passed);
    assert!(!present.detail.contains("super-secret-value"));

    let missing = grade_signing_secret(None, &[], false);
    assert!(!missing.passed);
    assert!(!grade_signing_secret(Some("   "), &[], false).passed);
}

#[test]
fn signing_secret_grader_non_production_accepts_weak_secret() {
    // Outside production, any non-empty secret, current or rotation, is enough.
    assert!(grade_signing_secret(Some("changeme"), &[], false).passed);
    assert!(grade_signing_secret(Some("short"), &[], false).passed);
    assert!(grade_signing_secret(Some("changeme"), &["also-weak".to_owned()], false).passed);
}

#[test]
fn signing_secret_grader_production_rejects_weak_secret() {
    // In production the grader runs the same validator as app boot, so `deploy check`
    // never passes a release that would exit on startup.
    let demo = grade_signing_secret(Some("changeme"), &[], true);
    assert!(!demo.passed, "demo value must fail in production");
    assert!(demo.hint.is_some());
    assert!(!demo.detail.contains("changeme"));

    let short = grade_signing_secret(Some("too-short"), &[], true);
    assert!(!short.passed, "too-short secret must fail in production");
    assert!(!short.detail.contains("too-short"));
}

#[test]
fn signing_secret_grader_production_accepts_strong_secret() {
    // 64 chars, the length of `openssl rand -hex 32`: past the validator's minimum and
    // not a demo value.
    let strong = "a".repeat(64);
    let check = grade_signing_secret(Some(&strong), &[], true);
    assert!(
        check.passed,
        "strong production secret should pass: {}",
        check.detail
    );
    assert!(!check.detail.contains(&strong));
}

#[test]
fn signing_secret_grader_production_missing_fails() {
    let check = grade_signing_secret(None, &[], true);
    assert!(!check.passed);
    assert!(check.hint.is_some());
}

#[test]
fn signing_secret_grader_production_rejects_weak_previous_secret() {
    // App boot exits on any weak `previous_secrets` entry, so preflight fails on one too.
    let strong = "a".repeat(64);
    let check = grade_signing_secret(Some(&strong), &["changeme".to_owned()], true);
    assert!(
        !check.passed,
        "weak previous_secrets entry must fail in production"
    );
    assert!(check.hint.is_some());
    assert!(!check.detail.contains("changeme"));
    assert!(
        check.detail.contains("previous"),
        "detail should name the rotation secret: {}",
        check.detail
    );
}

#[test]
fn signing_secret_grader_production_accepts_strong_previous_secrets() {
    let strong = "a".repeat(64);
    let previous = vec!["b".repeat(64), "c".repeat(64)];
    let check = grade_signing_secret(Some(&strong), &previous, true);
    assert!(
        check.passed,
        "strong current + strong previous should pass: {}",
        check.detail
    );
}

#[test]
fn signing_secret_grader_non_production_ignores_weak_previous_secret() {
    let check = grade_signing_secret(Some("dev-secret"), &["changeme".to_owned()], false);
    assert!(check.passed);
}

#[test]
fn database_url_grader_never_echoes_value() {
    // `[database]` configured, so the missing-URL case fails.
    let absent = Path::new("autumn-deploy-no-such-migrations-dir-echo-guard");
    let present = grade_database_url(Some("postgres://user:pw@host/db"), absent, true, false);
    assert!(present.passed);
    assert!(!present.detail.contains("pw"));
    assert!(!grade_database_url(None, absent, true, false).passed);
}

#[test]
fn database_url_grader_passes_for_db_free_app() {
    // No migrations and no `[database]`: there is nothing to connect to.
    let tmp = tempfile::TempDir::new().unwrap();
    let absent_migrations = tmp.path().join("migrations");
    assert!(!absent_migrations.exists());
    let check = grade_database_url(None, &absent_migrations, false, false);
    assert!(
        check.passed,
        "DB-free app should pass the DB-URL preflight: {}",
        check.detail
    );
}

#[test]
fn database_url_grader_fails_for_db_backed_runtime_without_url() {
    // No migrations or `[database]`, but a DB-backed feature (e.g. `jobs.backend =
    // "postgres"`) needs a pool at startup, so a missing URL fails preflight.
    let tmp = tempfile::TempDir::new().unwrap();
    let absent_migrations = tmp.path().join("migrations");
    assert!(!absent_migrations.exists());
    let check = grade_database_url(None, &absent_migrations, false, true);
    assert!(
        !check.passed,
        "DB-backed runtime feature without a URL must fail preflight"
    );
    assert!(
        check.hint.is_some(),
        "the failure should carry an actionable remediation hint"
    );
}

#[test]
fn database_url_grader_passes_for_db_backed_runtime_with_url() {
    let tmp = tempfile::TempDir::new().unwrap();
    let absent_migrations = tmp.path().join("migrations");
    assert!(!absent_migrations.exists());
    let check = grade_database_url(
        Some("postgres://user:pw@host/db"),
        &absent_migrations,
        false,
        true,
    );
    assert!(
        check.passed,
        "DB-backed runtime feature with a URL should pass: {}",
        check.detail
    );
    assert!(!check.detail.contains("pw"));
}

#[test]
fn database_url_grader_fails_for_db_backed_app_without_url() {
    // A migrations directory marks the app as database-backed.
    let tmp = tempfile::TempDir::new().unwrap();
    let migrations = tmp.path().join("migrations");
    std::fs::create_dir(&migrations).unwrap();
    let check = grade_database_url(None, &migrations, false, false);
    assert!(
        !check.passed,
        "DB-backed app without a URL should fail preflight"
    );
    assert!(
        check.hint.is_some(),
        "the failure should carry an actionable remediation hint"
    );
}

#[test]
fn shard_only_config_resolves_a_usable_db_url() {
    use autumn_web::config::{DatabaseConfig, ShardConfig};

    // A shard-only app has no control URL, but `autumn migrate` targets the shard's
    // `primary_url`, so preflight passes.
    let db = DatabaseConfig {
        shards: vec![ShardConfig {
            name: "shard0".to_owned(),
            primary_url: "postgres://user:pw@shard0/app".to_owned(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(db.effective_primary_url().is_none());

    let url = resolve_writable_db_url(&db);
    assert_eq!(url, Some("postgres://user:pw@shard0/app"));

    let tmp = tempfile::TempDir::new().unwrap();
    let migrations = tmp.path().join("migrations");
    std::fs::create_dir(&migrations).unwrap();
    let check = grade_database_url(url, &migrations, true, false);
    assert!(
        check.passed,
        "shard-only app with migrations should pass the DB-URL preflight: {}",
        check.detail
    );
    assert!(!check.detail.contains("pw"));
}

#[test]
fn replica_only_config_resolves_no_writable_url_and_fails_with_migrations() {
    use autumn_web::config::DatabaseConfig;

    // `autumn migrate` never targets a replica (see `migrate::build_targets`), so a
    // replica-only app with migrations has no writable URL and fails preflight.
    let db = DatabaseConfig {
        replica_url: Some("postgres://user:pw@replica/app".to_owned()),
        ..Default::default()
    };
    assert!(db.effective_primary_url().is_none());

    let url = resolve_writable_db_url(&db);
    assert_eq!(
        url, None,
        "replica_url alone is not a writable migration target"
    );

    let tmp = tempfile::TempDir::new().unwrap();
    let migrations = tmp.path().join("migrations");
    std::fs::create_dir(&migrations).unwrap();
    let check = grade_database_url(url, &migrations, true, false);
    assert!(
        !check.passed,
        "replica-only app with migrations must fail the DB-URL preflight"
    );
    assert!(
        check.hint.is_some(),
        "the failure should carry an actionable remediation hint"
    );
    assert!(!check.detail.contains("pw"));
}

#[test]
fn migrate_check_passes_when_no_migrations_dir() {
    let dir = std::env::temp_dir().join("autumn-deploy-no-such-migrations-dir-xyz");
    let check = grade_migrate_check(&dir);
    assert!(
        check.passed,
        "absent migrations dir should pass: {}",
        check.detail
    );
}

#[test]
fn is_production_profile_matches_runtime_rule() {
    assert!(is_production_profile(Some("prod")));
    assert!(is_production_profile(Some("production")));
    assert!(!is_production_profile(Some("dev")));
    assert!(!is_production_profile(Some("staging")));
    assert!(!is_production_profile(None));
}

#[test]
fn requires_database_pool_detects_postgres_backends() {
    use autumn_web::config::{AutumnConfig, SchedulerBackend};

    let mut config = AutumnConfig::default();
    assert!(!requires_database_pool(&config));

    config.jobs.backend = "postgres".to_owned();
    assert!(requires_database_pool(&config));

    let mut config = AutumnConfig::default();
    config.scheduler.backend = SchedulerBackend::Postgres;
    assert!(requires_database_pool(&config));

    let mut config = AutumnConfig::default();
    config.jobs.backend = "redis".to_owned();
    assert!(!requires_database_pool(&config));
}

#[test]
fn rollback_dispatch_does_not_load_media_config() {
    // Only `plan` and `up` load the media config, so a typo in `[media.*]` cannot block
    // a rollback. The load reads the filesystem, so this asserts on the dispatch source.
    let src = deploy_source();
    // Built at runtime so this test's own source is not counted as a call site.
    let needle = ["load_media_host_config", "(&resolved)?"].concat();
    let call_sites = src.matches(needle.as_str()).count();
    assert_eq!(
        call_sites, 2,
        "expected exactly two fallible load-media call sites (Plan + Up), found {call_sites}",
    );

    let run_body = src
        .split("pub fn run(action: DeployAction)")
        .nth(1)
        .expect("run() present");
    let rollback_arm = run_body
        .split("DeployAction::Rollback =>")
        .nth(1)
        .expect("Rollback arm present");
    let rollback_line = rollback_arm
        .split("DeployAction::Up")
        .next()
        .expect("Up arm follows Rollback");
    assert!(
        !rollback_line.contains("load_media_host_config"),
        "the Rollback arm must not load the media config",
    );
    let check_arm = run_body
        .split("DeployAction::Check =>")
        .nth(1)
        .and_then(|s| s.split("DeployAction::Rollback").next())
        .expect("Check arm present");
    assert!(
        !check_arm.contains("load_media_host_config"),
        "the Check arm must not load the media config",
    );
}

#[test]
fn media_provisioning_is_deferred_past_app_cutover_in_up() {
    // MediaMTX provisioning mutates the host and has no teardown, so it runs only after
    // every host's cutover commits; a rolled-back release must not be left against a
    // moved media daemon. Asserted on the source order of the `up` path.
    let src = deploy_source();
    let up_body = src
        .split("fn run_up(")
        .nth(1)
        .and_then(|s| s.split("fn run_rollback(").next())
        .expect("run_up body present");

    let preflight_at = up_body
        .find("check_media_host_preflight(input.media_cfg")
        .expect("preflight call present on the up path");
    // Cutovers happen inside this loop; a failed host returns from the halt block right
    // after it, so nothing past that point runs.
    let commit_at = up_body
        .find("for (index, host_plan) in plan.hosts.iter().enumerate()")
        .expect("per-host execution loop present on the up path");
    let provision_at = up_body
        .find("provision_media_host(input.media_cfg, executor)?;")
        .expect("deferred provisioning call present on the up path");

    assert!(
        preflight_at < commit_at,
        "media preflight must precede the per-host execution loop",
    );
    assert!(
        commit_at < provision_at,
        "MediaMTX provisioning must run only AFTER every host's cutover commits — so a \
             rolled-back or halted rollout (which returns from the loop's halt path) never \
             reaches it",
    );

    // The preflight runs the doctor checks but never the mutating controller ops.
    let preflight_fn = src
        .split("fn check_media_host_preflight(")
        .nth(1)
        .and_then(|s| s.split("fn provision_media_host(").next())
        .expect("check_media_host_preflight present");
    assert!(
        preflight_fn.contains("collect_media_doctor_checks"),
        "preflight must run the doctor checks",
    );
    assert!(
        !preflight_fn.contains("ensure_installed_ops"),
        "preflight must NOT drive the mutating controller ops (write/restart)",
    );

    let after_commit = &up_body[commit_at..];
    assert!(
        after_commit.contains("provision_media_host(input.media_cfg, executor)?;"),
        "provisioning must sit on the post-commit path (unreachable when a host's \
             deploy errors out and the rollout halts)",
    );
}

#[test]
fn media_binary_install_runs_before_cutover_in_up() {
    // The MediaMTX binary install (#1974) only adds a file at an empty path, so it runs
    // before cutover: a failed install halts the rollout and the app is never live
    // without its media daemon.
    let src = deploy_source();
    let up_body = src
        .split("fn run_up(")
        .nth(1)
        .and_then(|s| s.split("fn run_rollback(").next())
        .expect("run_up body present");

    let loop_at = up_body
        .find("for (index, host_plan) in plan.hosts.iter().enumerate()")
        .expect("per-host execution loop present");
    let install_at = up_body
        .find("ops.splice(0..0, media_binary_install_ops(input.media_cfg));")
        .expect("the media binary install is spliced into the host's ops");
    let proxy_install_at = up_body
        .find("ops.splice(0..0, install);")
        .expect("the proxy install splice is present");
    let provision_at = up_body
        .find("provision_media_host(input.media_cfg, executor)?;")
        .expect("deferred provisioning call present");

    assert!(loop_at < install_at, "install runs inside the host's turn");
    assert!(
        install_at < proxy_install_at,
        "spliced before the proxy install, so it runs right after it"
    );
    assert!(install_at < provision_at);
}

// ── Fleet rollout driver (#1621) ──────────────────────────
//
// These drive the whole loop (probe → plan → per-host execute) through `run_up_with`
// against one recording fake per host. `run_up` resolves every filesystem-coupled
// step and hands it in as data, so nothing here touches a host or the filesystem.

/// The read-only probe labels a rollout is allowed to run before (and without)
/// mutating anything. Enumerated here, not imported, so a new mutating op can
/// never quietly join the allowlist: the "zero mutations" assertions below are
/// only as strong as this list is short.
const READ_ONLY_PROBES: [&str; 3] = ["proxy-compat-probe", "detect-current", "probe-release-dir"];

/// The exact ordered `Run` labels of today's single-host zero-downtime
/// redeploy — the same vector `redeploy_produces_exact_zero_downtime_sequence`
/// (`exec.rs`) pins, restated here so a fleet host's sequence is asserted
/// against the protected contract and not merely against itself.
const REDEPLOY_RUN_LABELS: [&str; 13] = [
    "proxy-snapshot-unit",
    "proxy-install",
    "proxy-restart-if-changed",
    "prepare-dirs",
    "daemon-reload",
    "start-candidate",
    "migrate",
    "readiness-gate",
    "proxy-flip",
    "commit-markers",
    "record-proxy-options",
    "drain-old",
    "prune",
];

/// The exact ordered `Run` labels ONE host records in a fleet-wide rollback:
/// the read-only previous-release probe, then the UNCHANGED on-demand
/// `rollback_ops` sequence (`write-target-unit` is an upload, so it is not a
/// `Run`). Restated here rather than imported so a fleet rollback can never
/// quietly grow a step the single-host rollback does not have.
const FLEET_ROLLBACK_RUN_LABELS: [&str; 7] = [
    "resolve-previous",
    "daemon-reload",
    "restart-previous",
    "proxy-flip",
    "commit-markers",
    "readiness-gate",
    "drain-rolled-back-slot",
];

const FLEET_RELEASE_ID: &str = "20260714T120000Z";
const FLEET_PUBLIC_PORT: u16 = 3000;

/// The halt report inside a [`DeployError::FleetHalted`], or a panic naming
/// what came instead. Every fleet-failure test asserts on the same shape, so
/// unwrapping it once keeps those assertions about the FLEET rather than about
/// the boxing.
fn fleet_halt_of(err: &DeployError) -> &FleetHalt {
    match err {
        DeployError::FleetHalted(halt) => halt,
        other => panic!("expected a fleet halt, got: {other:?}"),
    }
}

fn fleet_of(hosts: &[&str]) -> ResolvedFleet {
    ResolvedFleet::resolve(
        &DeployConfig {
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("a well-formed fleet resolves")
}

/// Probe stdout for a host already serving on the blue slot. The unit/options
/// delimiters are deliberately absent, so the installed proxy port and the
/// proxy-options marker both degrade to `Absent` — "nothing to conflict with",
/// the shape a legacy host presents.
fn redeploy_probe() -> String {
    "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n".to_owned()
}

/// Probe stdout for a host with nothing installed yet.
fn first_deploy_probe() -> String {
    "first\n---autumn-kamal-proxy-list---\n".to_owned()
}

/// Probe stdout whose `shared/proxy-options` marker is PRESENT but unparseable
/// (no tab field) — the fail-closed `#2074` shape.
fn unreadable_proxy_options_probe() -> String {
    "redeploy:blue\t3001\n\
         ---autumn-kamal-proxy-list---\n\
         ---autumn-kamal-proxy-unit---\n\
         --http-port 3000\n\
         ---autumn-kamal-proxy-options---\n\
         garbage\n"
        .to_owned()
}

/// A `kamal-proxy deploy --help` capture carrying every flag the cutover uses,
/// so the compat probe passes.
fn compatible_deploy_help() -> &'static str {
    "Usage:\n  kamal-proxy deploy SERVICE [flags]\n\nFlags:\n  \
         --target host:port\n  --health-check-path string\n  --host strings\n  \
         --tls\n  --deploy-timeout duration\n  --drain-timeout duration\n  \
         --force\n\
         ---autumn-kamal-proxy-remove-help---\
         Usage:\n  kamal-proxy remove SERVICE [flags]\n"
}

fn fleet_manifests() -> Vec<exec::ManifestUpload> {
    vec![exec::ManifestUpload {
        local: PathBuf::from("/local/autumn.toml"),
        remote_basename: "autumn.toml".to_owned(),
    }]
}

/// Script one host as a healthy redeploy: compatible proxy, serving on blue,
/// no release-dir collision.
fn script_redeploy(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
) -> fleet::test_support::FleetRecorder {
    recorder
        .script(host, "proxy-compat-probe", compatible_deploy_help())
        .script(host, "detect-current", redeploy_probe())
        .script(host, "probe-release-dir", "absent")
}

/// Script one host as a healthy FIRST deploy.
fn script_first_deploy(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
) -> fleet::test_support::FleetRecorder {
    recorder
        .script(host, "proxy-compat-probe", compatible_deploy_help())
        .script(host, "detect-current", first_deploy_probe())
        .script(host, "probe-release-dir", "absent")
}

/// Script one BARE host (issue #1607, AC-1): the compat probe answers nothing,
/// which is what a host with no kamal-proxy at `/usr/local/bin` looks like.
fn script_bare_first_deploy(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
) -> fleet::test_support::FleetRecorder {
    recorder
        .script(host, "proxy-compat-probe", "")
        .script(host, "detect-current", first_deploy_probe())
        .script(host, "probe-release-dir", "absent")
}

#[test]
fn a_bare_host_installs_the_proxy_as_the_first_op_of_its_own_turn() {
    // #1607: the install runs at the head of the host's own turn, not in the probe
    // phase, so no host is touched until every host is graded.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_bare_first_deploy(recorder, "web-a");
    recorder = script_bare_first_deploy(recorder, "web-b");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a bare fleet deploys after preparing each host");

    for host in ["web-a", "web-b"] {
        let labels = recorder.run_labels_for(host);
        let install = labels
            .iter()
            .position(|l| *l == "install-proxy")
            .unwrap_or_else(|| panic!("host {host} must be prepared: {labels:?}"));
        let first_mutating = recorder
            .first_mutating(host, &READ_ONLY_PROBES)
            .expect("a deployed host mutates something");
        assert_eq!(
            labels[install..install + 2].to_vec(),
            vec!["install-proxy", "proxy-install"],
            "the install must precede the proxy unit it supervises on {host}: {labels:?}"
        );
        assert!(
            recorder
                .positions_of("install-proxy")
                .contains(&first_mutating),
            "host preparation must be the FIRST thing that touches {host} \
                 (its first mutating call was at tape position {first_mutating})"
        );
    }

    // Every read-only probe on the fleet tape precedes the first install.
    let first_install = *recorder
        .positions_of("install-proxy")
        .first()
        .expect("the fleet prepares a host");
    for label in READ_ONLY_PROBES {
        let last_probe = *recorder
            .positions_of(label)
            .last()
            .unwrap_or_else(|| panic!("every host runs {label}"));
        assert!(
            last_probe < first_install,
            "the probe phase must finish before anything is installed: {label} at \
                 {last_probe}, first install at {first_install}"
        );
    }
}

#[test]
fn a_bare_redeploy_host_is_prepared_before_its_marker_repair() {
    // With no proxy binary and a drifted live-slot marker, the proxy install still comes
    // first: the repair is only worth attempting once the proxy exists.
    let fleet = fleet_of(&["web-a"]);
    // The marker says blue (3001) but the proxy serves green (3002), so the deploy
    // follows the proxy and repairs the marker.
    let drifted = "redeploy:blue\t3001\n\
             ---autumn-kamal-proxy-list---\n\
             Service   Host          Target            State    TLS\n\
             myapp     example.com   127.0.0.1:3002   running  no\n\
             ---autumn-kamal-proxy-unit---\n--http-port 3000\n"
        .to_owned();
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-a", "proxy-compat-probe", "")
        .script("web-a", "detect-current", drifted)
        .script("web-a", "probe-release-dir", "absent");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a bare, drifted host deploys after being prepared");

    let labels = recorder.run_labels_for("web-a");
    let install = labels
        .iter()
        .position(|l| *l == "install-proxy")
        .expect("a bare host is prepared");
    let repair = labels
        .iter()
        .position(|l| *l == exec::LIVE_SLOT_REPAIR_LABEL)
        .expect("a drifted marker is repaired");
    assert!(
        install < repair,
        "host preparation must precede the marker repair: {labels:?}"
    );
    let first_mutating = recorder
        .first_mutating("web-a", &READ_ONLY_PROBES)
        .expect("a deployed host mutates something");
    assert!(
        recorder
            .positions_of("install-proxy")
            .contains(&first_mutating),
        "host preparation is still the FIRST thing that touches the host"
    );
}

#[test]
fn declining_host_preparation_refuses_a_bare_host_without_touching_it() {
    // #1607: `[deploy] install_proxy = false` must reach the assessor through the real
    // call site, and a declined host must be left untouched, not half-prepared.
    let mut cfg = fleet_cfg(&["web-a"]);
    cfg.install_proxy = false;
    let fleet = ResolvedFleet::resolve(&cfg, "myapp").expect("a one-host fleet resolves");
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-a", "proxy-compat-probe", "")
        .script("web-a", "detect-current", first_deploy_probe())
        .script("web-a", "probe-release-dir", "absent");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a bare host with host prep declined must refuse");
    let message = err.to_string();
    assert!(
        message.contains("install_proxy"),
        "the refusal must name the setting in force: {message}"
    );
    assert_eq!(
        recorder.run_labels_for("web-a"),
        vec!["proxy-compat-probe"],
        "a declined host must be left untouched"
    );
}

#[test]
fn a_failed_host_preparation_halts_the_rollout_and_touches_no_later_host() {
    // Host preparation is a pre-cutover op: its failure compensates this host and the
    // rest of the fleet is never reached.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_bare_first_deploy(recorder, "web-a");
    recorder = script_bare_first_deploy(recorder, "web-b");
    recorder = recorder.fail("web-a", "install-proxy");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a failed host preparation must fail the rollout");
    assert!(
        err.to_string().contains("install-proxy"),
        "the failing step is named: {err}"
    );
    // web-a stopped at its first op; only the first-deploy teardown follows.
    let web_a = recorder.run_labels_for("web-a");
    let (probes, rest) = web_a.split_at(READ_ONLY_PROBES.len());
    assert_eq!(probes, READ_ONLY_PROBES);
    assert_eq!(rest[0], "install-proxy");
    assert!(
        rest[1..].iter().all(|l| l.starts_with("teardown-")),
        "only compensation may follow a failed host preparation: {web_a:?}"
    );
    // …and web-b was only probed.
    assert_eq!(
        recorder.run_labels_for("web-b"),
        READ_ONLY_PROBES.to_vec(),
        "a halt must leave every later host untouched"
    );
}

#[test]
fn a_host_that_already_has_the_proxy_is_never_prepared() {
    // The compat probe answers on both hosts, so nothing is installed.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_first_deploy(recorder, "web-a");
    recorder = script_redeploy(recorder, "web-b");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("an equipped fleet deploys");

    assert!(
        recorder.positions_of("install-proxy").is_empty(),
        "an equipped host must never be re-prepared"
    );
}

/// The release a compensated redeploy host rolls BACK to — the blue release it
/// was serving before this run flipped it to green.
const PREVIOUS_RELEASE_DIR: &str = "/srv/autumn/myapp/releases/20260101T000000Z";

/// Script the two read-only probes a compensating rollback runs on a host: the
/// previous-release marker, and the §4.7 precheck that the dir it names still
/// exists. `target_dir` is the precheck's answer (`present`/`absent`/garbage).
fn script_compensation(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
    target_dir: &'static str,
) -> fleet::test_support::FleetRecorder {
    recorder
        .script(
            host,
            "resolve-previous",
            format!("prev:{PREVIOUS_RELEASE_DIR}\tblue\t3001"),
        )
        .script(host, "probe-rollback-target", target_dir)
}

/// The ordered `Run` labels of a compensating rollback on one host: the two
/// read-only probes, then the unchanged on-demand `rollback_ops` sequence
/// (`write-target-unit` is an upload, so it is not a `Run`).
const COMPENSATION_RUN_LABELS: [&str; 8] = [
    "resolve-previous",
    "probe-rollback-target",
    "daemon-reload",
    "restart-previous",
    "proxy-flip",
    "commit-markers",
    "readiness-gate",
    "drain-rolled-back-slot",
];

/// The `Run` labels a host records for a full redeploy plus the compensating
/// rollback that followed it.
fn redeploy_then_compensated(migrated: bool) -> Vec<&'static str> {
    READ_ONLY_PROBES
        .iter()
        .copied()
        .chain(
            REDEPLOY_RUN_LABELS
                .iter()
                .copied()
                .filter(|label| migrated || *label != "migrate"),
        )
        .chain(COMPENSATION_RUN_LABELS)
        .collect()
}

/// Build a driver input over `fleet` with every fleet-wide value fixed, so the
/// per-host op vectors are byte-comparable against the single-host builders.
struct FleetFixture {
    env_file: exec::Secret,
    manifests: Vec<exec::ManifestUpload>,
    proxy: proxy::KamalProxyController,
    media_cfg: media::MediaMtxHostConfig,
    binary: PathBuf,
}

impl FleetFixture {
    fn new() -> Self {
        Self {
            env_file: exec::Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=topsecret\n"),
            manifests: fleet_manifests(),
            proxy: proxy::KamalProxyController::new(60),
            media_cfg: media::MediaMtxHostConfig::default(),
            binary: PathBuf::from("/local/target/release/myapp"),
        }
    }

    /// The production shape: a halt compensates the hosts that already cut over.
    fn input<'a>(
        &'a self,
        fleet: &'a ResolvedFleet,
    ) -> FleetUpInput<'a, proxy::KamalProxyController> {
        FleetUpInput {
            profile: "prod",
            app_name: "myapp",
            fleet,
            proxy: &self.proxy,
            checks: &[],
            env_file: &self.env_file,
            binary: &self.binary,
            manifests: &self.manifests,
            release_id: FLEET_RELEASE_ID,
            public_port: FLEET_PUBLIC_PORT,
            media_cfg: &self.media_cfg,
            ffmpeg_bin: "ffmpeg",
            // No `--only`: the rollout covers everything the config declares.
            configured_host_count: fleet.hosts.len(),
            db: FleetDatabaseFacts::default(),
            // Durable, so the non-durable jobs warning (tested on its own) stays off
            // every driver tape.
            jobs_backend: "postgres",
            scheduler_in_process: false,
            auto_rollback: true,
            bake: None,
            metrics_path: "/actuator/metrics",
            bake_host: Some("app.example.com"),
        }
    }

    /// Halt-and-freeze: stop at the first failure and change nothing else, for
    /// inspection (#1621, §4.7 — the internal seam behind the `--no-rollback`
    /// flag the fleet CLI surface adds).
    fn input_frozen<'a>(
        &'a self,
        fleet: &'a ResolvedFleet,
    ) -> FleetUpInput<'a, proxy::KamalProxyController> {
        FleetUpInput {
            profile: "prod",
            app_name: "myapp",
            auto_rollback: false,
            ..self.input(fleet)
        }
    }

    /// The exact ordered calls today's SINGLE-host `run_up` would record for
    /// `cfg` on the given path — built from the same unchanged per-host
    /// builders, driven through the same plain recording fake.
    fn todays_calls(
        &self,
        cfg: &ResolvedDeployConfig,
        mode: fleet::HostMode,
        migrate: exec::MigrateStep,
    ) -> Vec<exec::test_support::RecordedCall> {
        let slots = match mode {
            fleet::HostMode::First => exec::SlotPlan::first(FLEET_PUBLIC_PORT),
            fleet::HostMode::Redeploy => {
                exec::SlotPlan::redeploy(FLEET_PUBLIC_PORT, exec::SLOT_BLUE)
            }
        };
        let release_dir = format!("{}/{FLEET_RELEASE_ID}", cfg.releases_dir());
        let unit = render_app_unit(
            cfg,
            &release_dir,
            slots.candidate_port,
            slots.candidate_slot,
        );
        let ops = match mode {
            fleet::HostMode::First => exec::first_deploy_ops(
                cfg,
                &self.proxy,
                &unit,
                self.env_file.clone(),
                &self.binary,
                &self.manifests,
                FLEET_RELEASE_ID,
                &slots,
                migrate,
            ),
            fleet::HostMode::Redeploy => exec::cutover_ops(
                cfg,
                &self.proxy,
                &unit,
                self.env_file.clone(),
                &self.binary,
                &self.manifests,
                FLEET_RELEASE_ID,
                &slots,
                &self.proxy.proxy_service_options(),
                migrate,
            ),
        };
        let recorder = exec::test_support::RecordingExecutor::new();
        exec::run_ops(&ops, &recorder).expect("the recording fake never fails");
        recorder.calls()
    }
}

#[test]
fn fleet_halted_carries_only_host_names_and_static_labels() {
    // Every `FleetHalted` field is a host name or a static op label, never a shell
    // line, remote path or source error: a migration driver error can embed the
    // database URL.
    let err = fleet_halted(
        &fleet::FleetPlan {
            hosts: vec![
                fleet::HostPlan {
                    host: "web-a".to_owned(),
                    mode: fleet::HostMode::Redeploy,
                    migrate: exec::MigrateStep::Run,
                },
                fleet::HostPlan {
                    host: "web-b".to_owned(),
                    mode: fleet::HostMode::Redeploy,
                    migrate: exec::MigrateStep::Skip,
                },
            ],
        },
        &[
            fleet::HostOutcome::Degraded { label: "prune" },
            fleet::HostOutcome::AmbiguousMarkers,
        ],
        // Populate the degraded and manual lists so the secrets check covers them.
        &[("web-a".to_owned(), "prune")],
        "web-b".to_owned(),
        "migrate",
    );

    let rendered = format!("{err}\n{err:?}");
    assert!(
        rendered.contains("web-b") && rendered.contains("migrate"),
        "the halt must name the failing host and step: {rendered}"
    );
    assert!(
        rendered.contains("prune") && rendered.contains("web-a"),
        "the degraded log must name the host and the housekeeping label: {rendered}"
    );
    assert!(
        rendered.contains(fleet::MANUAL_AMBIGUOUS_MARKERS),
        "an ambiguous-marker host must be reported as needing a human: {rendered}"
    );
    assert!(
        rendered.contains("NOT rolled back"),
        "the halt must state that the schema did not come back with the binaries: \
             {rendered}"
    );
    for secret in [
        "postgres://",
        "topsecret",
        "AUTUMN_SECURITY__SIGNING_SECRET",
        "systemd-run",
    ] {
        assert!(
            !rendered.contains(secret),
            "FleetHalted must never carry `{secret}`: {rendered}"
        );
    }
}

// ── #2267: a halted rollout or drift sends a #1610 operator alert ───────

#[derive(Default)]
struct CapturingChannel {
    received: Arc<std::sync::Mutex<Vec<Alert>>>,
}

impl AlertChannel for CapturingChannel {
    fn name(&self) -> &'static str {
        "capturing"
    }
    fn deliver<'a>(&'a self, alert: &'a Alert) -> autumn_web::alerts::AlertDeliveryFuture<'a> {
        let received = Arc::clone(&self.received);
        let cloned = alert.clone();
        Box::pin(async move {
            received.lock().expect("lock").push(cloned);
            Ok(())
        })
    }
}

fn sample_halt() -> FleetHalt {
    FleetHalt {
        failed_host: "web-b".to_owned(),
        failed_step: "migrate",
        rolled_back: vec!["web-a".to_owned()],
        torn_down: vec![],
        still_on_new: vec![],
        degraded: vec![("web-a".to_owned(), "prune")],
        route_removal_failed: vec![],
        manual: vec![("web-c".to_owned(), fleet::MANUAL_AMBIGUOUS_MARKERS)],
    }
}

#[test]
fn alert_channels_for_respects_the_enabled_master_switch() {
    // #2267: `[alerts] enabled = false` wins over a configured transport.
    let alerts = autumn_web::alerts::AlertConfig {
        enabled: false,
        pagerduty_routing_key: Some("R0123".to_owned()),
        ..Default::default()
    };
    let http = autumn_web::config::HttpConfig::default();

    assert!(
        alert_channels_for(&alerts, &http).is_empty(),
        "a disabled [alerts] config must build no channel"
    );
}

#[test]
fn alert_channels_for_builds_channels_when_active() {
    let alerts = autumn_web::alerts::AlertConfig {
        enabled: true,
        pagerduty_routing_key: Some("R0123".to_owned()),
        ..Default::default()
    };
    let http = autumn_web::config::HttpConfig::default();

    assert_eq!(
        alert_channels_for(&alerts, &http).len(),
        1,
        "an enabled [alerts] config with a destination must build a channel"
    );
}

#[test]
fn deploy_alert_channels_for_profile_is_empty_without_a_configured_destination() {
    // No fixture project, so the load resolves to defaults or fails; either way it must
    // not panic and must build no channel.
    assert!(deploy_alert_channels_for_profile("prod").is_empty());
}

#[test]
fn declared_alert_config_in_reads_the_target_profile_section() {
    // #2267: the fallback layers the target profile like `load_runtime_config`, so a
    // production-only destination is found.
    let dir = tempfile::TempDir::new().expect("temp project dir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.test\"\n\n\
             [profile.prod.alerts]\npagerduty_routing_key = \"R0123\"\n",
    )
    .expect("write autumn.toml");

    let (alerts, _http) = declared_alert_config_in(&[dir.path().to_path_buf()], "prod")
        .expect("the merged [alerts] subtree deserializes");

    assert_eq!(alerts.pagerduty_routing_key.as_deref(), Some("R0123"));
}

#[test]
fn declared_alert_config_in_ignores_an_unrelated_bad_section() {
    // The case this fallback exists for: a malformed other section must not block
    // reading `[alerts]`.
    let dir = tempfile::TempDir::new().expect("temp project dir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.test\"\n\n\
             [scheduler]\nbackend = 12345\n\n\
             [alerts]\npagerduty_routing_key = \"R0123\"\n",
    )
    .expect("write autumn.toml");

    let (alerts, _http) = declared_alert_config_in(&[dir.path().to_path_buf()], "prod")
        .expect("a bad [scheduler] value must not break the [alerts] read");

    assert_eq!(alerts.pagerduty_routing_key.as_deref(), Some("R0123"));
}

#[test]
fn declared_alert_config_in_fails_closed_on_an_unreadable_profile_override() {
    // #2267: falling back to the base config could page a destination the profile
    // override was meant to change or disable.
    let dir = tempfile::TempDir::new().expect("temp project dir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.test\"\n\n\
             [alerts]\npagerduty_routing_key = \"base-key\"\n",
    )
    .expect("write autumn.toml");
    std::fs::write(dir.path().join("autumn-prod.toml"), "not valid toml")
        .expect("write autumn-prod.toml");

    assert!(
        declared_alert_config_in(&[dir.path().to_path_buf()], "prod").is_none(),
        "a malformed profile override file must fail closed, not fall back to base config"
    );
}

#[test]
fn declared_alert_config_in_fails_closed_on_an_unknown_alerts_key() {
    // #2267: a typo like `enabeld` fails `load_runtime_config` and lands here. A lenient
    // read would drop it and leave alerts on, undoing the operator's attempt to turn
    // them off.
    let dir = tempfile::TempDir::new().expect("temp project dir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.test\"\n\n\
             [alerts]\nenabeld = false\npagerduty_routing_key = \"R0123\"\n",
    )
    .expect("write autumn.toml");

    assert!(
        declared_alert_config_in(&[dir.path().to_path_buf()], "prod").is_none(),
        "a typo'd [alerts] key must fail closed, not silently default enabled back to true"
    );
}

#[test]
fn apply_alert_env_overrides_reads_autumn_alerts_env_vars() {
    // #2267: a destination set only by env var, the recommended way to supply a
    // secret, must still fire on the TOML-only fallback.
    use autumn_web::config::MockEnv;
    let alerts = autumn_web::alerts::AlertConfig::default();
    let http = autumn_web::config::HttpConfig::default();
    let env = MockEnv::new().with("AUTUMN_ALERTS__PAGERDUTY_ROUTING_KEY", "R9999");

    let (alerts, _http) = apply_alert_env_overrides(alerts, http, &env);

    assert_eq!(alerts.pagerduty_routing_key.as_deref(), Some("R9999"));
}

#[test]
fn apply_alert_env_overrides_can_disable_a_toml_configured_destination() {
    // #2267: AUTUMN_ALERTS__ENABLED=false must still silence a destination the
    // TOML-only read already found.
    use autumn_web::config::MockEnv;
    let alerts = autumn_web::alerts::AlertConfig {
        pagerduty_routing_key: Some("R0123".to_owned()),
        ..Default::default()
    };
    let http = autumn_web::config::HttpConfig::default();
    let env = MockEnv::new().with("AUTUMN_ALERTS__ENABLED", "false");

    let (alerts, _http) = apply_alert_env_overrides(alerts, http, &env);

    assert!(!alerts.is_active());
}

#[test]
fn build_fleet_halted_alert_is_scheduled_task_failure() {
    let alert = build_fleet_halted_alert(&sample_halt(), "myapp", "production");
    assert_eq!(alert.condition, AlertCondition::ScheduledTaskFailure);
    assert_eq!(alert.title, "Fleet rollout halted");
    assert_eq!(
        alert.dedup_key,
        "scheduled_task_failure:deploy-fleet-halted:myapp:production"
    );
    assert!(
        alert.summary.contains("web-b") && alert.summary.contains("migrate"),
        "the alert must name the failing host and step: {}",
        alert.summary
    );
    assert_eq!(
        alert.where_to_look, "autumn deploy status",
        "review finding on #2267: must not point at the /actuator/tasks default"
    );
}

#[test]
fn build_fleet_halted_alert_is_scoped_to_profile_for_dedup() {
    // #2267: staging and production halts stay separate incidents even when they
    // share one PagerDuty routing key.
    let staging = build_fleet_halted_alert(&sample_halt(), "myapp", "staging");
    let production = build_fleet_halted_alert(&sample_halt(), "myapp", "production");

    assert_ne!(staging.dedup_key, production.dedup_key);
}

#[test]
fn build_fleet_halted_alert_is_scoped_to_app_name_for_dedup() {
    let app_one = build_fleet_halted_alert(&sample_halt(), "app-one", "production");
    let app_two = build_fleet_halted_alert(&sample_halt(), "app-two", "production");

    assert_ne!(app_one.dedup_key, app_two.dedup_key);
}

#[test]
fn build_fleet_halted_alert_carries_only_host_names_and_static_labels() {
    // Mirrors `FleetHalted`'s own secrets check: the alert is built only from its
    // fields, so it can carry no more.
    let alert = build_fleet_halted_alert(&sample_halt(), "myapp", "production");
    let rendered = format!("{alert:?}");
    for secret in [
        "postgres://",
        "topsecret",
        "AUTUMN_SECURITY__SIGNING_SECRET",
        "systemd-run",
    ] {
        assert!(
            !rendered.contains(secret),
            "a fleet-halted alert must never carry `{secret}`: {rendered}"
        );
    }
}

#[test]
fn deliver_fleet_halted_alert_reaches_configured_channel() {
    let capture = Arc::new(std::sync::Mutex::new(Vec::new()));
    let channel = Arc::new(CapturingChannel {
        received: Arc::clone(&capture),
    });
    let channels: Vec<Arc<dyn AlertChannel>> = vec![channel];

    deliver_alert(
        &channels,
        &build_fleet_halted_alert(&sample_halt(), "myapp", "production"),
    );

    let delivered = capture.lock().expect("lock").clone();
    assert_eq!(delivered.len(), 1, "exactly one alert must be delivered");
    assert_eq!(delivered[0].condition, AlertCondition::ScheduledTaskFailure);
}

#[test]
fn deliver_alert_is_noop_without_channels() {
    // No `[alerts]` means no channels: delivery must not panic and does nothing.
    deliver_alert(
        &[],
        &build_fleet_halted_alert(&sample_halt(), "myapp", "production"),
    );
}

#[test]
fn build_drift_alert_is_scheduled_task_failure_scoped_to_profile() {
    let report = fleet::DriftReport {
        releases: vec![
            ("web-a".to_owned(), fleet::ReleaseId::Known("r1".to_owned())),
            ("web-b".to_owned(), fleet::ReleaseId::Known("r2".to_owned())),
        ],
        version_drift: true,
        state_drift: vec![("web-b".to_owned(), fleet::DRIFT_HOST_NOT_DEPLOYED)],
    };

    let alert = build_drift_alert(&report, "myapp", "production");

    assert_eq!(alert.condition, AlertCondition::ScheduledTaskFailure);
    assert_eq!(alert.title, "Fleet drift detected");
    assert_eq!(
        alert.dedup_key,
        "scheduled_task_failure:deploy-drift:myapp:production"
    );
    assert!(
        alert.summary.contains("release"),
        "version drift must be named in the summary: {}",
        alert.summary
    );
    assert_eq!(
        alert.where_to_look, "autumn deploy status",
        "review finding on #2267: must not point at the /actuator/tasks default"
    );
}

#[test]
fn build_drift_alert_is_scoped_to_profile_for_dedup() {
    let report = fleet::DriftReport {
        releases: vec![],
        version_drift: false,
        state_drift: vec![("web-a".to_owned(), fleet::DRIFT_LIVE_SLOT_MARKER)],
    };

    let staging = build_drift_alert(&report, "myapp", "staging");
    let production = build_drift_alert(&report, "myapp", "production");

    assert_ne!(staging.dedup_key, production.dedup_key);
}

#[test]
fn build_drift_alert_is_scoped_to_app_name_for_dedup() {
    let report = fleet::DriftReport {
        releases: vec![],
        version_drift: false,
        state_drift: vec![("web-a".to_owned(), fleet::DRIFT_LIVE_SLOT_MARKER)],
    };

    let app_one = build_drift_alert(&report, "app-one", "production");
    let app_two = build_drift_alert(&report, "app-two", "production");

    assert_ne!(app_one.dedup_key, app_two.dedup_key);
}

#[test]
fn deliver_drift_alert_reaches_configured_channel() {
    let capture = Arc::new(std::sync::Mutex::new(Vec::new()));
    let channel = Arc::new(CapturingChannel {
        received: Arc::clone(&capture),
    });
    let channels: Vec<Arc<dyn AlertChannel>> = vec![channel];
    let report = fleet::DriftReport {
        releases: vec![],
        version_drift: false,
        state_drift: vec![("web-a".to_owned(), fleet::DRIFT_LIVE_SLOT_MARKER)],
    };

    deliver_alert(&channels, &build_drift_alert(&report, "myapp", "staging"));

    let delivered = capture.lock().expect("lock").clone();
    assert_eq!(delivered.len(), 1);
    assert_eq!(
        delivered[0].dedup_key,
        "scheduled_task_failure:deploy-drift:myapp:staging"
    );
}

#[test]
fn fleet_of_one_matches_todays_single_host_sequence() {
    // #1621: a one-host fleet runs the same ops, in the same order, with the same
    // rendered shell as the single-host path. Proven against the per-host
    // builders, not against a remembered vector.
    let fleet = fleet_of(&["203.0.113.10"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "203.0.113.10");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a scripted one-host fleet deploys cleanly");

    // The exact label vector, behind the read-only prologue.
    let expected_labels: Vec<&'static str> = READ_ONLY_PROBES
        .iter()
        .copied()
        .chain(REDEPLOY_RUN_LABELS)
        .collect();
    assert_eq!(
        recorder.run_labels_for("203.0.113.10"),
        expected_labels,
        "a one-host fleet must run today's exact zero-downtime sequence"
    );

    // Byte-for-byte the same calls (shells, upload paths, modes) as the
    // single-host builders produce.
    let observed = recorder.calls_for("203.0.113.10");
    let (probes, mutating) = observed.split_at(READ_ONLY_PROBES.len());
    assert_eq!(
        probes
            .iter()
            .filter_map(exec::test_support::RecordedCall::run_label)
            .collect::<Vec<_>>(),
        READ_ONLY_PROBES.to_vec(),
        "the rollout prologue must be read-only probes only"
    );
    assert_eq!(
        mutating,
        fixture
            .todays_calls(
                &fleet.hosts[0],
                fleet::HostMode::Redeploy,
                exec::MigrateStep::Run
            )
            .as_slice(),
        "a one-host fleet's ops must be byte-identical to today's single-host ops"
    );
}

#[test]
fn fleet_of_one_first_deploy_matches_todays_single_host_sequence() {
    // The same proof on the first-deploy path, which carries the pre-start
    // migration too (#1607).
    let fleet = fleet_of(&["203.0.113.10"]);
    let recorder = fleet::test_support::FleetRecorder::new()
        .script(
            "203.0.113.10",
            "proxy-compat-probe",
            compatible_deploy_help(),
        )
        .script("203.0.113.10", "detect-current", first_deploy_probe())
        .script("203.0.113.10", "probe-release-dir", "absent");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a scripted one-host first deploy runs cleanly");

    let observed = recorder.calls_for("203.0.113.10");
    let (_, mutating) = observed.split_at(READ_ONLY_PROBES.len());
    assert_eq!(
        mutating,
        fixture
            .todays_calls(
                &fleet.hosts[0],
                fleet::HostMode::First,
                exec::MigrateStep::Run
            )
            .as_slice(),
        "a one-host first deploy must be byte-identical to today's single-host first deploy"
    );
    assert!(
        recorder.run_labels_for("203.0.113.10").contains(&"migrate"),
        "the first-deploy path migrates before the release takes traffic (#1607)"
    );
}

#[test]
fn rolling_order_replaces_hosts_strictly_in_sequence() {
    // A rolling deploy is safe only if host k+1 is not touched until host k has
    // cut over. Asserted on the fleet-wide tape, the only structure that records
    // cross-host order.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a scripted three-host fleet rolls out cleanly");

    // Each host runs its own complete redeploy vector; only the first carries the
    // fleet's single migration.
    for (index, host) in hosts.iter().enumerate() {
        let expected: Vec<&'static str> = READ_ONLY_PROBES
            .iter()
            .copied()
            .chain(
                REDEPLOY_RUN_LABELS
                    .iter()
                    .copied()
                    .filter(|l| index == 0 || *l != "migrate"),
            )
            .collect();
        assert_eq!(
            recorder.run_labels_for(host),
            expected,
            "{host} must run the full per-host sequence ({}the migration)",
            if index == 0 { "with " } else { "without " }
        );
    }

    // Host k+1's first mutating op comes after host k's proxy-flip. Read-only
    // probes all run up front, so they are excluded.
    for pair in hosts.windows(2) {
        let (previous, next) = (pair[0], pair[1]);
        let flip = recorder
            .index_of(previous, "proxy-flip")
            .unwrap_or_else(|| panic!("{previous} must cut over"));
        let first_mutation = recorder
            .first_mutating(next, &READ_ONLY_PROBES)
            .unwrap_or_else(|| panic!("{next} must be deployed"));
        assert!(
            flip < first_mutation,
            "{next} must not be touched until {previous} has cut over: \
                 {previous}'s proxy-flip at {flip}, {next}'s first mutation at {first_mutation}"
        );
    }
}

#[test]
fn unreadable_marker_on_any_host_aborts_before_any_mutation() {
    // Every per-host fail-closed refusal is evaluated for all hosts before the
    // first is touched. Host 3's `shared/proxy-options` marker is unparseable
    // (#2074), so the whole rollout is refused with hosts 1 and 2 untouched.
    let fleet = fleet_of(&["web-a", "web-b", "web-c"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in ["web-a", "web-b"] {
        recorder = script_redeploy(recorder, host);
    }
    recorder = recorder
        .script("web-c", "proxy-compat-probe", compatible_deploy_help())
        .script("web-c", "detect-current", unreadable_proxy_options_probe())
        .script("web-c", "probe-release-dir", "absent");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("an unprovable proxy-options marker must refuse the rollout");
    let message = err.to_string();
    assert!(
        message.contains("web-c"),
        "the refusal must name the offending HOST, got: {message}"
    );
    assert!(
        message.contains("proxy-options") && message.contains("#2074"),
        "the refusal must keep the single-host #2074 message, got: {message}"
    );

    let mutating = recorder.mutating(&READ_ONLY_PROBES);
    assert!(
        mutating.is_empty(),
        "a refused rollout must mutate NOTHING anywhere in the fleet, got: {mutating:?}"
    );
}

#[test]
fn existing_release_dir_on_any_host_refuses_the_rollout() {
    // The release id has one-second granularity, so a fast retry can reuse it.
    // Re-uploading into a dir `shared/previous-release` still points at would make
    // a rollback roll forward. Refuse before touching anything, naming the host.
    let fleet = fleet_of(&["web-a", "web-b", "web-c"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in ["web-a", "web-c"] {
        recorder = script_redeploy(recorder, host);
    }
    recorder = recorder
        .script("web-b", "proxy-compat-probe", compatible_deploy_help())
        .script("web-b", "detect-current", redeploy_probe())
        .script("web-b", "probe-release-dir", "present");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("an existing release dir must refuse the rollout");
    let message = err.to_string();
    assert!(
        message.contains("web-b") && message.contains(FLEET_RELEASE_ID),
        "the refusal must name the host and the colliding release, got: {message}"
    );

    let mutating = recorder.mutating(&READ_ONLY_PROBES);
    assert!(
        mutating.is_empty(),
        "a refused rollout must mutate NOTHING anywhere in the fleet, got: {mutating:?}"
    );
}

#[test]
fn a_failed_host_halts_the_rollout_and_leaves_later_hosts_untouched() {
    // Host 2's readiness gate fails before its flip, so its candidate is torn down
    // and its old release keeps serving. The rollout halts: host 3 is never
    // touched, and host 1 is left on the new release and named.
    //
    // Runs with `auto_rollback: false` (`--no-rollback`). The default path, which
    // compensates web-a, is `a_pre_boundary_failure_rolls_the_already_cut_over_hosts_back`.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = recorder.fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input_frozen(&fleet), |cfg| {
        Ok(recorder.executor(cfg))
    })
    .expect_err("a mid-rollout failure must halt the rollout");

    let halt = fleet_halt_of(&err);
    assert!(
        halt.degraded.is_empty() && halt.manual.is_empty(),
        "a clean pre-boundary halt needs no degraded/manual rows: {:?} / {:?}",
        halt.degraded,
        halt.manual
    );
    assert_eq!(
        halt.failed_host, "web-b",
        "the halt must name the failing host"
    );
    assert_eq!(
        halt.failed_step, "readiness-gate",
        "the halt must name the failing step"
    );
    assert_eq!(
        halt.rolled_back,
        vec!["web-b".to_owned()],
        "a pre-boundary failure rolls the failing host's candidate back"
    );
    assert!(
        halt.torn_down.is_empty(),
        "a redeploy host is rolled back, not torn down: {:?}",
        halt.torn_down
    );
    assert_eq!(
        halt.still_on_new,
        vec!["web-a".to_owned()],
        "the already-cut-over hosts must be named so they can be compensated"
    );

    assert!(
        recorder.run_labels_for("web-a").contains(&"prune"),
        "web-a must have completed its cutover"
    );
    let web_b = recorder.run_labels_for("web-b");
    assert!(
        web_b.contains(&"readiness-gate")
            && !web_b.contains(&"proxy-flip")
            && web_b.contains(&"teardown-candidate-unit")
            && web_b.contains(&"teardown-candidate-dir"),
        "web-b must fail at the gate, never flip, and tear its candidate down: {web_b:?}"
    );
    // web-c was probed in the prologue and then never touched.
    let web_c: Vec<_> = recorder
        .mutating(&READ_ONLY_PROBES)
        .into_iter()
        .filter(|(host, _)| host == "web-c")
        .collect();
    assert!(
        web_c.is_empty(),
        "the rollout must halt: web-c must be mutated in no way, got: {web_c:?}"
    );
}

// ── Fleet compensation (#1621) ───────────────────────────────────────────

#[test]
fn a_pre_boundary_failure_rolls_the_already_cut_over_hosts_back() {
    // Host 2's readiness gate fails before its flip, so its own auto-rollback tears
    // the candidate down, but host 1 has already cut over. Left alone the fleet
    // would run two versions, so host 1 is compensated with the on-demand rollback
    // primitives. Host 3 was never reached and stays untouched.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_compensation(recorder, "web-a", "present").fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a mid-rollout failure must halt the rollout");

    // web-a ran its full cutover, then the same ops `autumn deploy rollback` runs.
    assert_eq!(
        recorder.run_labels_for("web-a"),
        redeploy_then_compensated(true),
        "web-a must be rolled back with the on-demand rollback primitives"
    );
    assert!(
        recorder
            .mutating(&READ_ONLY_PROBES)
            .iter()
            .all(|(host, _)| host != "web-c"),
        "web-c was never reached, so compensation must not touch it either"
    );

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.rolled_back,
        vec!["web-a".to_owned(), "web-b".to_owned()],
        "both the compensated host and the self-torn-down host are back on their \
             previous release"
    );
    assert!(
        halt.still_on_new.is_empty() && halt.torn_down.is_empty() && halt.manual.is_empty(),
        "the fleet converged: nothing left forward, nothing manual — got {:?} / {:?} / {:?}",
        halt.still_on_new,
        halt.torn_down,
        halt.manual
    );
}

#[test]
fn a_post_boundary_functional_failure_compensates_newest_first_including_itself() {
    // Host 2's ssh transport drops during `drain-old`, after its flip, so it is on
    // the new release and is compensated too. Compensation runs newest cutover
    // first, which shrinks the mixed window instead of widening it.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_compensation(recorder, "web-a", "present");
    recorder =
        script_compensation(recorder, "web-b", "present").transport_fail("web-b", "drain-old");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a post-boundary failure must halt the rollout");

    // `restart-previous` belongs only to `rollback_ops`, so it marks each host's
    // compensation on the fleet-wide tape.
    let web_b = recorder
        .index_of("web-b", "restart-previous")
        .expect("web-b must be compensated — it is live on the new release");
    let web_a = recorder
        .index_of("web-a", "restart-previous")
        .expect("web-a must be compensated");
    assert!(
        web_b < web_a,
        "compensation must run in REVERSE rollout order: web-b's rollback at \
             {web_b}, web-a's at {web_a}"
    );
    assert!(
        recorder.index_of("web-c", "restart-previous").is_none(),
        "web-c never cut over, so it must not be rolled back"
    );

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_host, "web-b");
    assert_eq!(
        halt.failed_step, "ssh-transport",
        "a dropped transport attributes to the transport, never to a fabricated \
             step label"
    );
    assert_eq!(
        halt.rolled_back,
        vec!["web-a".to_owned(), "web-b".to_owned()],
        "the post-boundary host is compensated TOO — it is on the new release"
    );
    assert!(
        halt.still_on_new.is_empty(),
        "the fleet must converge on one version: {:?}",
        halt.still_on_new
    );
}

#[test]
fn a_completed_first_deploy_is_compensated_by_teardown_not_rollback() {
    // A first-deploy host has no `shared/previous-release` marker, so there is
    // nothing to roll back to. It is compensated by the first-deploy teardown,
    // which returns it to nothing-installed so the next `deploy up` takes the
    // first-deploy path again.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_first_deploy(recorder, "web-a");
    recorder = script_redeploy(recorder, "web-b").fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a mid-rollout failure must halt the rollout");

    let web_a = recorder.run_labels_for("web-a");
    for teardown in [
        "teardown-candidate-unit",
        "teardown-candidate-dir",
        "teardown-current-symlink",
        "teardown-slot-markers",
        // #2270: without this the public port keeps answering 502.
        "proxy-deregister",
    ] {
        assert!(
            web_a.contains(&teardown),
            "a compensated first deploy must run `{teardown}`: {web_a:?}"
        );
    }
    assert!(
        !web_a.contains(&"resolve-previous") && !web_a.contains(&"restart-previous"),
        "a first-deploy host has no previous release, so it must never be sent \
             through the rollback primitives: {web_a:?}"
    );

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.torn_down,
        vec!["web-a".to_owned()],
        "the compensated first deploy is reported as torn down, not rolled back"
    );
    assert_eq!(
        halt.rolled_back,
        vec!["web-b".to_owned()],
        "the failing redeploy host's own candidate teardown still stands"
    );
    assert!(
        halt.still_on_new.is_empty(),
        "nothing may be left on the new release"
    );
}

#[test]
fn a_completed_first_deploy_compensation_removes_the_proxy_route() {
    // #2270: a completed first deploy has a live proxy route. The compensating
    // teardown removes it, socket-pinned like every kamal-proxy call, as its own
    // step after the app teardown (including `teardown-last-deploy`) succeeded, so
    // a failure on the route step cannot be mistaken for an earlier one.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_first_deploy(recorder, "web-a");
    recorder = script_redeploy(recorder, "web-b").fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a mid-rollout failure must halt the rollout");

    let calls = recorder.calls_for("web-a");
    let labels: Vec<&str> = calls
        .iter()
        .filter_map(|call| match call {
            exec::test_support::RecordedCall::Run { label, .. } => Some(*label),
            exec::test_support::RecordedCall::Upload { .. } => None,
        })
        .collect();
    let deregister_at = labels
        .iter()
        .position(|l| *l == "proxy-deregister")
        .expect("the compensated first deploy must deregister the proxy route");
    let last_deploy_at = labels
        .iter()
        .position(|l| *l == "teardown-last-deploy")
        .expect("the teardown must still record its result");
    assert!(
        last_deploy_at < deregister_at,
        "the app teardown, marker write included, must fully finish BEFORE the \
             separate route-removal step starts: {labels:?}"
    );

    let shell = calls
        .iter()
        .find_map(|call| match call {
            exec::test_support::RecordedCall::Run { label, shell }
                if *label == "proxy-deregister" =>
            {
                Some(shell.as_str())
            }
            _ => None,
        })
        .expect("proxy-deregister ran");
    assert_eq!(shell, "env -u XDG_RUNTIME_DIR kamal-proxy remove 'myapp'");
}

#[test]
fn a_failed_deregister_reports_its_own_outcome_not_a_generic_compensation_failure() {
    // #2270: when proxy-deregister fails, the app teardown already ran and only
    // the route is stuck. This must not read as `CompensationFailed` ("still
    // serving, roll it back"): nothing is serving, and a first deploy has no
    // previous release to roll back to.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_first_deploy(recorder, "web-a").fail("web-a", "proxy-deregister");
    recorder = script_redeploy(recorder, "web-b").fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a mid-rollout failure must halt the rollout");

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.torn_down,
        vec!["web-a".to_owned()],
        "the app is gone, so this host is torn down, not still forward"
    );
    assert!(
        !halt.still_on_new.contains(&"web-a".to_owned()),
        "a failed deregister must never be told to `rollback` a host with \
             nothing installed: {:?}",
        halt.still_on_new
    );
    assert!(
        !halt.manual.iter().any(|(host, _)| host == "web-a"),
        "this is not a declined-automatically case: {:?}",
        halt.manual
    );
    // A dedicated field, so an alert built from `FleetHalt` can tell a clean
    // compensation from one whose route may still 502.
    assert_eq!(
        halt.route_removal_failed,
        vec![("web-a".to_owned(), "proxy-deregister")],
        "the route-removal failure must be preserved in a dedicated field: {:?}",
        halt.route_removal_failed
    );

    // The marker write is part of the app-teardown call, which ran before the
    // deregister failed, so it still lands.
    let calls = recorder.calls_for("web-a");
    let last_deploy_writes: Vec<&str> = calls
        .iter()
        .filter_map(|call| match call {
            exec::test_support::RecordedCall::Run { label, shell }
                if *label == "teardown-last-deploy" =>
            {
                Some(shell.as_str())
            }
            _ => None,
        })
        .collect();
    let last = *last_deploy_writes
        .last()
        .expect("the marker must still be recorded despite the deregister failure");
    assert!(
        last.contains("'torn down'") && !last.contains("'deployed'"),
        "a fully torn-down host must not report a successful deploy: {last}"
    );
}

#[test]
fn a_dropped_transport_on_deregister_still_reads_as_torn_down() {
    // #2270: a transport failure carries no op label (`failed_step_label` reports
    // `"ssh-transport"`). The route removal is its own call, so any failure there
    // still means the app teardown already succeeded.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_first_deploy(recorder, "web-a").transport_fail("web-a", "proxy-deregister");
    recorder = script_redeploy(recorder, "web-b").fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a mid-rollout failure must halt the rollout");

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.torn_down,
        vec!["web-a".to_owned()],
        "a dropped transport on the route step alone must not read as still forward"
    );
    assert!(
        !halt.still_on_new.contains(&"web-a".to_owned()),
        "must never suggest `rollback` a host with nothing installed: {:?}",
        halt.still_on_new
    );
}

#[test]
fn a_compensated_first_deploy_stops_reporting_a_successful_last_deploy() {
    // `CompensatedTeardown` returns web-a to nothing-installed, but its first
    // deploy already wrote `shared/last-deploy = deployed <ts>`. The teardown's last
    // op rewrites the marker to `torn down`, so `deploy status` does not report a
    // successful deploy on a host with no release.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_first_deploy(recorder, "web-a");
    recorder = script_redeploy(recorder, "web-b").fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a mid-rollout failure must halt the rollout");

    let calls = recorder.calls_for("web-a");
    let last_deploy_writes: Vec<(&'static str, &str)> = calls
        .iter()
        .filter_map(|call| match call {
            exec::test_support::RecordedCall::Run { label, shell }
                if shell.contains("shared/last-deploy") =>
            {
                Some((*label, shell.as_str()))
            }
            _ => None,
        })
        .collect();

    let (last_label, last_shell) = *last_deploy_writes
        .last()
        .expect("the compensated host writes the last-deploy marker at least once");
    assert_eq!(
        last_label, "teardown-last-deploy",
        "the TEARDOWN must have the last word on this host's last-deploy marker, \
             got: {last_deploy_writes:?}"
    );
    assert!(
        last_shell.contains("'torn down'") && !last_shell.contains("'deployed'"),
        "a torn-down host must not report a successful deploy: {last_shell}"
    );
    // Non-vacuous: the first deploy did record `deployed` before compensation.
    assert!(
        last_deploy_writes
            .iter()
            .any(|(label, shell)| *label == "record-proxy-options" && shell.contains("'deployed'")),
        "the first deploy must have recorded `deployed` first: {last_deploy_writes:?}"
    );
}

#[test]
fn a_failed_compensation_does_not_stop_the_earlier_hosts() {
    // Host 3 fails after its flip; compensation runs c → b → a and host 2's
    // rollback fails at `restart-previous`. Stopping there would leave more hosts
    // on the new release, so the driver continues to host 1 and reports host 2.
    // A compensation failure must never be swallowed (`let _ = run_one(..)`): that
    // is how a fleet silently stays mixed.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_compensation(recorder, "web-a", "present");
    recorder = script_compensation(recorder, "web-b", "present").fail("web-b", "restart-previous");
    recorder =
        script_compensation(recorder, "web-c", "present").transport_fail("web-c", "drain-old");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a post-boundary failure must halt the rollout");

    // web-b's rollback failed before its flip, so its restarted slot was disabled
    // again and it still serves the new release.
    let web_b = recorder.run_labels_for("web-b");
    assert!(
        web_b.contains(&"restart-previous")
            && !web_b
                .iter()
                .skip_while(|l| **l != "restart-previous")
                .any(|l| *l == "commit-markers")
            && web_b.contains(&"teardown-rollback-slot"),
        "web-b's rollback must fail before its flip and disable the slot it \
             restarted: {web_b:?}"
    );
    // …and web-a is still compensated afterwards.
    let web_a = recorder
        .index_of("web-a", "restart-previous")
        .expect("web-a must still be compensated after web-b's rollback failed");
    let web_b_attempt = recorder
        .index_of("web-b", "restart-previous")
        .expect("web-b's rollback was attempted");
    assert!(
        web_b_attempt < web_a,
        "the failed rollback must not stop the earlier host: web-b at \
             {web_b_attempt}, web-a at {web_a}"
    );

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.rolled_back,
        vec!["web-a".to_owned(), "web-c".to_owned()],
        "every host whose compensation SUCCEEDED is reported as rolled back"
    );
    assert_eq!(
        halt.still_on_new,
        vec!["web-b".to_owned()],
        "a host whose compensation failed is still on the new release and must be \
             named as such — reporting the attempt instead of the result is how an \
             operator believes a mixed fleet converged"
    );
}

#[test]
fn a_missing_rollback_target_dir_declines_the_rollback() {
    // `prune` runs per host, so the previous-release marker can name a dir this
    // host no longer has. Flipping at it would start a unit whose ExecStart points
    // nowhere and fail the readiness gate after the flip, with no teardown. The
    // precheck declines instead, and the host is reported.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in ["web-a", "web-b"] {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_compensation(recorder, "web-a", "absent").fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a mid-rollout failure must halt the rollout");

    let web_a = recorder.run_labels_for("web-a");
    assert!(
        web_a.contains(&"probe-rollback-target"),
        "the precheck must actually run: {web_a:?}"
    );
    assert!(
        !web_a.contains(&"restart-previous") && !web_a.contains(&"drain-rolled-back-slot"),
        "a declined rollback must run NO rollback ops: {web_a:?}"
    );
    assert_eq!(
        web_a.iter().filter(|label| **label == "proxy-flip").count(),
        1,
        "the declined host must keep exactly its cutover flip — zero further \
             flips: {web_a:?}"
    );

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.manual,
        vec![("web-a".to_owned(), fleet::MANUAL_ROLLBACK_TARGET_MISSING)],
        "the declined host must be reported with its reason"
    );
    assert_eq!(
        halt.still_on_new,
        vec!["web-a".to_owned()],
        "a host that was NOT rolled back is still on the new release"
    );
    assert_eq!(
        halt.rolled_back,
        vec!["web-b".to_owned()],
        "the failing host's own teardown still stands"
    );
}

#[test]
fn a_commit_markers_failure_is_never_auto_rolled_back() {
    // `commit-markers` writes previous-release, `current` and live-slot in one
    // remote call. A failure inside it can leave any subset applied, so a rollback
    // could land on the wrong release. Fail closed: halt, leave that host alone,
    // print the manual recovery. Earlier hosts are still compensated.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in ["web-a", "web-b"] {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_compensation(recorder, "web-a", "present").fail("web-b", "commit-markers");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("an ambiguous-marker failure must halt the rollout");

    let web_b = recorder.run_labels_for("web-b");
    for rollback_op in [
        "resolve-previous",
        "probe-rollback-target",
        "restart-previous",
        "drain-rolled-back-slot",
    ] {
        assert!(
            !web_b.contains(&rollback_op),
            "an ambiguous-marker host must see ZERO rollback-flavoured ops, got \
                 `{rollback_op}`: {web_b:?}"
        );
    }
    assert_eq!(
        recorder.run_labels_for("web-a"),
        redeploy_then_compensated(true),
        "the earlier host is still compensated"
    );

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_step, "commit-markers");
    assert_eq!(
        halt.manual,
        vec![("web-b".to_owned(), fleet::MANUAL_AMBIGUOUS_MARKERS)],
        "the ambiguous host must be reported as needing a human"
    );
    assert_eq!(
        halt.still_on_new,
        vec!["web-b".to_owned()],
        "it was not rolled back, so it is still on the new release"
    );
    assert_eq!(halt.rolled_back, vec!["web-a".to_owned()]);
}

#[test]
fn a_transport_failure_at_commit_markers_is_never_auto_rolled_back() {
    // The guard keys on the op that was running, not on the error shape.
    // `DeployExecError::Spawn` carries no label (`failed_step_label` reports
    // "ssh-transport"), so keying on the label would auto-roll-back a host whose
    // marker triple was never written.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in ["web-a", "web-b"] {
        recorder = script_redeploy(recorder, host);
    }
    recorder =
        script_compensation(recorder, "web-a", "present").transport_fail("web-b", "commit-markers");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("an ambiguous-marker failure must halt the rollout");

    let web_b = recorder.run_labels_for("web-b");
    for rollback_op in [
        "resolve-previous",
        "probe-rollback-target",
        "restart-previous",
        "drain-rolled-back-slot",
    ] {
        assert!(
            !web_b.contains(&rollback_op),
            "a host whose `commit-markers` failed must see ZERO rollback-flavoured \
                 ops whatever the error shape, got `{rollback_op}`: {web_b:?}"
        );
    }
    assert_eq!(
        recorder.run_labels_for("web-a"),
        redeploy_then_compensated(true),
        "the earlier host is still compensated"
    );

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.manual,
        vec![("web-b".to_owned(), fleet::MANUAL_AMBIGUOUS_MARKERS)],
        "the host with an unprovable marker triple must be reported as needing a human"
    );
    assert_eq!(
        halt.still_on_new,
        vec!["web-b".to_owned()],
        "it was not rolled back, so it is still on the new release"
    );
    assert_eq!(halt.rolled_back, vec!["web-a".to_owned()]);
}

#[test]
fn a_housekeeping_failure_degrades_the_host_and_continues_the_rollout() {
    // `prune` runs after the flip, so a failed cleanup of old release dirs affects
    // no traffic. The rollout warns, marks the host degraded and continues, and
    // the deploy succeeds because every host serves the new release.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = recorder.fail("web-b", "prune");
    let fixture = FleetFixture::new();

    run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect("a post-cutover housekeeping failure must not fail the rollout");

    assert_eq!(
        recorder.run_labels_for("web-c"),
        READ_ONLY_PROBES
            .iter()
            .copied()
            .chain(
                REDEPLOY_RUN_LABELS
                    .iter()
                    .copied()
                    .filter(|label| *label != "migrate")
            )
            .collect::<Vec<_>>(),
        "the rollout must CONTINUE past a degraded host"
    );
    let web_b = recorder.run_labels_for("web-b");
    assert!(
        web_b.contains(&"prune")
            && !web_b.contains(&"teardown-candidate-unit")
            && !web_b.contains(&"restart-previous"),
        "a degraded host is live and healthy: nothing may be torn down or rolled \
             back on it: {web_b:?}"
    );
    assert!(
        recorder.positions_of("resolve-previous").is_empty(),
        "a rollout that only degraded must compensate NOTHING anywhere"
    );
}

/// How the `drain-old-retry` probe on `web-b` answers in the #2279 tests.
enum DrainRetry {
    Stdout(&'static str),
    CommandFails,
    TransportFails,
}

/// A three-host rollout where `web-b`'s `drain-old` fails and its retry
/// answers `retry`. Every host can be compensated, unless `frozen`.
fn drain_old_failure_run(
    retry: &DrainRetry,
    frozen: bool,
) -> (fleet::test_support::FleetRecorder, Result<(), DeployError>) {
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_compensation(script_redeploy(recorder, host), host, "present");
    }
    recorder = recorder.fail("web-b", "drain-old");
    recorder = match retry {
        DrainRetry::Stdout(stdout) => recorder.script("web-b", "drain-old-retry", *stdout),
        DrainRetry::CommandFails => recorder.fail("web-b", "drain-old-retry"),
        DrainRetry::TransportFails => recorder.transport_fail("web-b", "drain-old-retry"),
    };
    let fixture = FleetFixture::new();
    let input = if frozen {
        fixture.input_frozen(&fleet)
    } else {
        fixture.input(&fleet)
    };
    let result = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)));
    (recorder, result)
}

/// Check that `web-b` ran exactly one retry, right after the failed
/// `drain-old`, against the same unit.
fn assert_one_retry_of_the_drained_unit(recorder: &fleet::test_support::FleetRecorder) {
    let web_b = recorder.run_labels_for("web-b");
    assert_eq!(
        web_b.iter().filter(|l| **l == "drain-old-retry").count(),
        1,
        "retry one time only: {web_b:?}"
    );
    assert!(
        web_b
            .windows(2)
            .any(|w| w == ["drain-old", "drain-old-retry"]),
        "the retry runs right after the failed drain: {web_b:?}"
    );
    let shell_of = |label: &str| {
        recorder
            .calls_for("web-b")
            .into_iter()
            .find_map(|call| match call {
                exec::test_support::RecordedCall::Run { label: l, shell } if l == label => {
                    Some(shell)
                }
                _ => None,
            })
            .expect("the op ran")
    };
    let drained = shell_of("drain-old");
    // The unit is the last word, already quoted.
    let unit = drained.rsplit(' ').next().expect("drain-old names a unit");
    assert!(
        shell_of("drain-old-retry").contains(&format!("unit={unit}")),
        "the retry must target the old slot `{unit}`, never the new one"
    );
}

#[test]
fn a_drain_old_failure_whose_old_slot_may_still_run_halts_the_rollout() {
    // #2279: the old slot runs job workers and the scheduler. If it may still run,
    // jobs and scheduled tasks run twice, so the rollout must not succeed.
    for retry in [
        DrainRetry::Stdout("not-stopped"),
        DrainRetry::Stdout("bash: -c: line 0"),
        DrainRetry::CommandFails,
        DrainRetry::TransportFails,
    ] {
        let (recorder, result) = drain_old_failure_run(&retry, false);
        let err = result.expect_err("an old slot that may still run must halt the rollout");

        assert_one_retry_of_the_drained_unit(&recorder);
        assert!(
            !recorder.run_labels_for("web-b").contains(&"prune"),
            "nothing more of the deploy runs on the halted host"
        );
        assert_eq!(
            recorder.run_labels_for("web-c"),
            READ_ONLY_PROBES.to_vec(),
            "the host after the halt must not be touched"
        );

        let halt = fleet_halt_of(&err);
        assert_eq!(halt.failed_host, "web-b");
        assert_eq!(halt.failed_step, "drain-old");
        assert_eq!(
            halt.rolled_back,
            vec!["web-a".to_owned(), "web-b".to_owned()],
            "both cut-over hosts are compensated, so each runs ONE slot again"
        );
        assert!(halt.still_on_new.is_empty(), "{:?}", halt.still_on_new);
        assert!(
            halt.degraded.is_empty(),
            "a live old slot is not housekeeping debris: {:?}",
            halt.degraded
        );
        assert_eq!(
            halt.risk(),
            None,
            "compensation left one slot running, so the risk is gone"
        );
    }
}

#[test]
fn a_frozen_drain_old_halt_leaves_the_hosts_and_names_the_risk() {
    // #2279 with `--no-rollback`: nothing is compensated, so the old slot may
    // still run at exit. The halt and its alert must name that risk.
    let (recorder, result) = drain_old_failure_run(&DrainRetry::Stdout("not-stopped"), true);
    let err = result.expect_err("a frozen halt is still a failure");

    assert!(
        recorder.positions_of("resolve-previous").is_empty(),
        "a frozen halt compensates nothing"
    );
    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_step, "drain-old");
    assert!(halt.rolled_back.is_empty(), "{:?}", halt.rolled_back);
    assert_eq!(
        halt.still_on_new,
        vec!["web-a".to_owned(), "web-b".to_owned()]
    );
    assert_eq!(halt.risk(), Some(fleet::OLD_SLOT_MAY_RUN_NOTE));
    let alert = build_fleet_halted_alert(halt, "myapp", "prod");
    assert_eq!(
        alert.details.get("risk").map(String::as_str),
        Some(fleet::OLD_SLOT_MAY_RUN_NOTE),
        "the alert must name the risk, not only the step"
    );
}

#[test]
fn a_drain_old_failure_whose_old_slot_is_proven_stopped_still_degrades() {
    // #2279: a transient failure that the retry clears is housekeeping, so the
    // rollout continues.
    let (recorder, result) = drain_old_failure_run(&DrainRetry::Stdout("stopped"), false);
    result.expect("a proven-stopped old slot must not fail the rollout");

    assert_one_retry_of_the_drained_unit(&recorder);
    assert!(
        !recorder
            .run_labels_for("web-b")
            .contains(&"restart-previous"),
        "the host stays on the new release"
    );
    assert_eq!(
        recorder.run_labels_for("web-c"),
        READ_ONLY_PROBES
            .iter()
            .copied()
            .chain(
                REDEPLOY_RUN_LABELS
                    .iter()
                    .copied()
                    .filter(|label| *label != "migrate")
            )
            .collect::<Vec<_>>(),
        "the rollout must continue past the degraded host"
    );
    assert!(
        recorder.positions_of("resolve-previous").is_empty(),
        "nothing is compensated"
    );
}

#[test]
fn a_single_host_drain_old_failure_keeps_todays_error_and_does_not_retry() {
    // #2279: N = 1 already fails the deploy, so it gets no retry.
    let fleet = fleet_of(&["203.0.113.10"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "203.0.113.10")
        .fail("203.0.113.10", "drain-old");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a single-host drain failure must fail the deploy");

    assert!(matches!(err, DeployError::Exec(_)), "{err:?}");
    assert_eq!(
        recorder.run_labels_for("203.0.113.10").last(),
        Some(&"drain-old"),
        "N = 1 stops at the failed drain and does not retry"
    );
}

#[test]
fn only_a_drain_old_halt_carries_a_risk() {
    assert_eq!(sample_halt().risk(), None, "a `migrate` halt adds no risk");
    let alert = build_fleet_halted_alert(&sample_halt(), "myapp", "production");
    assert!(
        !alert.details.contains_key("risk"),
        "other halts keep today's alert details"
    );
}

#[test]
fn compensation_never_touches_the_schema() {
    // Auto-rollback reverts binaries only. `rolling_deploy_blocked` grades `up.sql`
    // only, so an automatic `migrate down` would run unreviewed SQL mid-flip. The
    // error says so, or an operator would assume the schema went back too.
    let hosts = ["web-a", "web-b"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_compensation(recorder, "web-a", "present");
    recorder =
        script_compensation(recorder, "web-b", "present").transport_fail("web-b", "drain-old");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a post-boundary failure must halt the rollout");

    // Exactly one `migrate` in the whole run, on the first host's cutover, and
    // none after compensation began.
    let migrations = recorder.positions_of("migrate");
    assert_eq!(
        migrations.len(),
        1,
        "the fleet migrates once and compensation adds none: {migrations:?}"
    );
    let compensation_started = recorder
        .positions_of("resolve-previous")
        .first()
        .copied()
        .expect("compensation ran");
    assert!(
        migrations[0] < compensation_started,
        "the only migration must predate compensation: migrate at {}, compensation \
             from {compensation_started}",
        migrations[0]
    );
    assert!(
        err.to_string().contains("NOT rolled back"),
        "the halt must state that the schema did not come back with the binaries: {err}"
    );
}

/// The `DeployError::Exec` message of a failed single-host deploy.
fn single_host_exec_message(err: &DeployError) -> &str {
    match err {
        DeployError::Exec(message) => message,
        other => panic!("N = 1 must never produce fleet vocabulary, got: {other:?}"),
    }
}

/// The executor error a one-host deploy returns when `failed_step` fails
/// before the cutover.
fn pre_cutover_error(mode: fleet::HostMode, failed_step: &'static str) -> String {
    let source = Box::new(exec::DeployExecError::CommandFailed {
        label: failed_step,
        message: "scripted failure".to_owned(),
    });
    match mode {
        fleet::HostMode::Redeploy => exec::DeployExecError::CandidateRolledBack {
            failed_step,
            source,
        },
        fleet::HostMode::First => exec::DeployExecError::FirstDeployTornDown {
            failed_step,
            source,
        },
    }
    .to_string()
}

/// Run a one-host deploy in `mode` that fails at `failed_step`. Returns the
/// error message and the labels the host ran.
fn failed_single_host_deploy(
    mode: fleet::HostMode,
    failed_step: &'static str,
) -> (String, Vec<&'static str>) {
    let host = "203.0.113.10";
    let recorder = fleet::test_support::FleetRecorder::new();
    let recorder = match mode {
        fleet::HostMode::Redeploy => script_redeploy(recorder, host),
        fleet::HostMode::First => script_first_deploy(recorder, host),
    }
    .fail(host, failed_step);
    let fleet = fleet_of(&[host]);
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("the scripted failure must fail the deploy");
    (
        single_host_exec_message(&err).to_owned(),
        recorder.run_labels_for(host),
    )
}

#[test]
fn a_single_host_redeploy_rolled_back_after_migrate_names_the_schema() {
    // #2276: the candidate is torn down and the previous release serves, but the
    // migration stays applied. The error must say so.
    let (message, labels) = failed_single_host_deploy(fleet::HostMode::Redeploy, "readiness-gate");

    assert_eq!(
        message,
        format!(
            "{}\n\u{26A0}\u{FE0F}  {}",
            pre_cutover_error(fleet::HostMode::Redeploy, "readiness-gate"),
            fleet::SINGLE_HOST_SCHEMA_AHEAD_NOTE
        ),
        "the executor error stays first; the schema note follows it"
    );
    assert!(
        labels.contains(&"migrate") && !labels.contains(&"proxy-flip"),
        "the deploy must migrate, then stop at the gate: {labels:?}"
    );
}

#[test]
fn a_single_host_marker_repair_failure_keeps_todays_error() {
    // #2276: the live-slot marker repair runs before `migrate`. If it fails,
    // the schema did not move, so the error gets no schema note.
    let host = "203.0.113.10";
    // The marker says blue (3001), but the proxy serves green (3002).
    let drifted = "redeploy:blue\t3001\n\
             ---autumn-kamal-proxy-list---\n\
             Service   Host          Target            State    TLS\n\
             myapp     example.com   127.0.0.1:3002   running  no\n\
             ---autumn-kamal-proxy-unit---\n--http-port 3000\n"
        .to_owned();
    let recorder = fleet::test_support::FleetRecorder::new()
        .script(host, "proxy-compat-probe", compatible_deploy_help())
        .script(host, "detect-current", drifted)
        .script(host, "probe-release-dir", "absent")
        .fail_on_occurrence(host, exec::LIVE_SLOT_REPAIR_LABEL, 1);
    let fleet = fleet_of(&[host]);
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("the failed repair must fail the deploy");

    let labels = recorder.run_labels_for(host);
    assert!(
        !labels.contains(&"migrate"),
        "the repair runs before `migrate`: {labels:?}"
    );
    assert_eq!(
        single_host_exec_message(&err),
        pre_cutover_error(fleet::HostMode::Redeploy, exec::LIVE_SLOT_REPAIR_LABEL),
    );
}

#[test]
fn a_single_host_first_deploy_torn_down_after_migrate_names_the_schema() {
    // #2276: a first deploy migrates, then fails its gate. Nothing serves. The
    // note must not claim a previous release.
    let (message, labels) = failed_single_host_deploy(fleet::HostMode::First, "readiness-gate");

    assert_eq!(
        message,
        format!(
            "{}\n\u{26A0}\u{FE0F}  {}",
            pre_cutover_error(fleet::HostMode::First, "readiness-gate"),
            fleet::SINGLE_HOST_FIRST_DEPLOY_SCHEMA_NOTE
        ),
    );
    assert!(
        labels.contains(&"migrate"),
        "the first deploy must migrate before the gate: {labels:?}"
    );
}

#[test]
fn a_single_host_failure_before_migrate_keeps_todays_error() {
    // #2276: the deploy stopped before `migrate`, so the schema did not move.
    for mode in [fleet::HostMode::Redeploy, fleet::HostMode::First] {
        let (message, labels) = failed_single_host_deploy(mode, "daemon-reload");

        assert_eq!(
            message,
            pre_cutover_error(mode, "daemon-reload"),
            "{mode:?}: a failure before `migrate` keeps today's error verbatim"
        );
        assert!(
            !labels.contains(&"migrate"),
            "{mode:?}: the scripted failure must land before `migrate`: {labels:?}"
        );
    }
}

#[test]
fn a_single_host_failure_keeps_todays_error_and_compensates_nothing() {
    // N = 1 gets no fleet behavior: no degrade-and-continue, no compensation, no
    // state table. `prune` is the sharpest case: a fleet degrades and succeeds,
    // while one host fails. The #2276 schema note is only for a host whose
    // binaries went back.
    let fleet = fleet_of(&["203.0.113.10"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "203.0.113.10")
        .fail("203.0.113.10", "prune");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a single-host post-boundary failure must still fail the deploy");

    match &err {
        DeployError::Exec(message) => assert_eq!(
            *message,
            exec::DeployExecError::CommandFailed {
                label: "prune",
                message: "scripted failure".to_owned(),
            }
            .to_string(),
            "the single-host path must surface the raw executor error verbatim"
        ),
        other => panic!("N = 1 must never produce fleet vocabulary, got: {other:?}"),
    }
    assert_eq!(
        recorder.run_labels_for("203.0.113.10"),
        READ_ONLY_PROBES
            .iter()
            .copied()
            .chain(REDEPLOY_RUN_LABELS)
            .collect::<Vec<_>>(),
        "the one host runs today's exact sequence and nothing more — no \
             compensation, no extra probe"
    );
}

// ── Fleet-wide fail-closed refusals (#1621) ──────────────────────────────

/// A resolved fleet with `[deploy.tls]` enabled for a public hostname — the
/// shape §4.8 refuses for more than one host.
fn tls_fleet_of(hosts: &[&str]) -> ResolvedFleet {
    ResolvedFleet::resolve(
        &DeployConfig {
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            tls: autumn_web::config::DeployTlsConfig {
                enabled: true,
                host: Some("shop.example.com".to_owned()),
            },
            ..DeployConfig::default()
        },
        "myapp",
    )
    .expect("a well-formed TLS fleet resolves")
}

#[test]
fn the_fleet_refusals_name_their_config_key_and_spare_a_single_host() {
    // Three topologies that cannot be deployed safely to more than one host. Each
    // refusal is a pure predicate over the configured host count, decided before
    // any executor exists, and names the config key to change plus the issue.
    let sqlite = refuse_sqlite_fleet(3, true).expect_err("a sqlite fleet must be refused");
    assert!(
        sqlite.contains("sqlite") && sqlite.contains("#1621"),
        "the sqlite refusal must name the backend and the issue: {sqlite}"
    );
    assert!(
        sqlite.contains("[database]"),
        "the sqlite refusal must name the config section to change: {sqlite}"
    );

    let media = refuse_media_fleet(3, true).expect_err("a media fleet must be refused");
    assert!(
        media.contains("[media.mediamtx]") && media.contains("#1621"),
        "the media refusal must name the config key and the issue: {media}"
    );

    let tls = refuse_tls_fleet(3, true).expect_err("a TLS fleet must be refused");
    assert!(
        tls.contains("[deploy.tls]") && tls.contains("#1621"),
        "the TLS refusal must name the config key and the issue: {tls}"
    );
    assert!(
        tls.contains("load balancer"),
        "the TLS refusal must point at LB-terminated TLS: {tls}"
    );

    // None of the three constrains a single-host deploy.
    assert!(refuse_sqlite_fleet(1, true).is_ok());
    assert!(refuse_media_fleet(1, true).is_ok());
    assert!(refuse_tls_fleet(1, true).is_ok());
    // Nor a fleet without the offending feature.
    assert!(refuse_sqlite_fleet(3, false).is_ok());
    assert!(refuse_media_fleet(3, false).is_ok());
    assert!(refuse_tls_fleet(3, false).is_ok());
}

#[test]
fn writable_db_is_sqlite_reads_the_url_the_deploy_would_ship() {
    // The refusal grades the URL `build_env_file` writes to every host, so it
    // follows the primary/compat/shard resolution. Reduced to a bool so the URL
    // never reaches the driver.
    use autumn_web::config::DatabaseConfig;
    let sqlite = DatabaseConfig {
        url: Some("sqlite://app.db".to_owned()),
        ..DatabaseConfig::default()
    };
    assert!(writable_db_is_sqlite(&sqlite));

    let postgres = DatabaseConfig {
        url: Some("postgres://user:pw@db.internal/app".to_owned()),
        ..DatabaseConfig::default()
    };
    assert!(!writable_db_is_sqlite(&postgres));
    assert!(!writable_db_is_sqlite(&DatabaseConfig::default()));
}

#[test]
fn a_sqlite_fleet_is_refused_before_any_remote_command() {
    // Every host gets the same database URL, so a `sqlite://` fleet is N separate
    // database files serving different data behind one load balancer. Refused
    // with zero remote commands, probes included.
    let fleet = fleet_of(&["web-a", "web-b", "web-c"]);
    let recorder = fleet::test_support::FleetRecorder::new();
    let fixture = FleetFixture::new();
    let input = FleetUpInput {
        profile: "prod",
        app_name: "myapp",
        db: FleetDatabaseFacts {
            sqlite: true,
            ..FleetDatabaseFacts::default()
        },
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a sqlite fleet must be refused");

    match &err {
        DeployError::Config(message) => assert!(
            message.contains("sqlite") && message.contains("#1621"),
            "the refusal must name the backend and the issue: {message}"
        ),
        other => panic!("expected a config refusal, got: {other:?}"),
    }
    assert!(
        recorder.mutating(&[]).is_empty(),
        "a refused fleet must run NO remote command at all, probes included: {:?}",
        recorder.mutating(&[])
    );
}

#[test]
fn a_media_fleet_is_refused_before_any_remote_command() {
    // `provision_media_host` has no teardown or rollback path, so a fleet would
    // get N MediaMTX daemons with divergent recordings and nothing to undo them.
    // Refusing here is also what makes the driver's unguarded `executors[0]`
    // media call correct.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let recorder = fleet::test_support::FleetRecorder::new();
    let mut fixture = FleetFixture::new();
    fixture.media_cfg.enabled = true;
    let input = fixture.input(&fleet);

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a media-enabled fleet must be refused");

    match &err {
        DeployError::Config(message) => assert!(
            message.contains("[media.mediamtx]") && message.contains("#1621"),
            "the refusal must name the config key and the issue: {message}"
        ),
        other => panic!("expected a config refusal, got: {other:?}"),
    }
    assert!(
        recorder.mutating(&[]).is_empty(),
        "a refused fleet must run NO remote command at all, probes included: {:?}",
        recorder.mutating(&[])
    );
}

#[test]
fn a_tls_fleet_is_refused_before_any_remote_command() {
    // kamal-proxy runs per host, so N hosts would each attempt ACME for the same
    // `[deploy.tls] host` behind a load balancer: only one can answer a challenge
    // and the rest burn Let's Encrypt rate limits. TLS terminates at the LB.
    let fleet = tls_fleet_of(&["web-a", "web-b"]);
    let recorder = fleet::test_support::FleetRecorder::new();
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input(&fleet), |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a TLS-enabled fleet must be refused");

    match &err {
        DeployError::Config(message) => assert!(
            message.contains("[deploy.tls]") && message.contains("load balancer"),
            "the refusal must name the config key and point at LB-terminated TLS: \
                 {message}"
        ),
        other => panic!("expected a config refusal, got: {other:?}"),
    }
    assert!(
        recorder.mutating(&[]).is_empty(),
        "a refused fleet must run NO remote command at all, probes included: {:?}",
        recorder.mutating(&[])
    );
}

#[test]
fn up_refuses_the_whole_fleet_when_one_host_fails_preflight() {
    // #2269: `run_up_with` never re-checks preflight. The gate is
    // `refuse_if_preflight_failed`, which `run_up` calls before building any
    // executor; this test composes the two by hand. The next test proves `run_up`
    // keeps that order.
    let fleet = fleet_of(&["web-a", "web-b", "web-c"]);
    let checks = vec![
        PreflightCheck::pass("signing_secret", "ok"),
        PreflightCheck::fail("ssh_reachability", "unreachable", "check the network")
            .scoped(Some("web-b".to_owned())),
    ];
    let recorder = fleet::test_support::FleetRecorder::new();
    let fixture = FleetFixture::new();
    let executor_builds = std::cell::Cell::new(0_usize);

    let err = refuse_if_preflight_failed(&checks)
        .and_then(|()| {
            run_up_with(&fixture.input(&fleet), |cfg| {
                executor_builds.set(executor_builds.get() + 1);
                Ok(recorder.executor(cfg))
            })
        })
        .expect_err("a failing host must refuse the whole rollout");

    assert!(
        matches!(err, DeployError::PreflightFailed(1)),
        "expected PreflightFailed(1), got {err:?}"
    );
    assert_eq!(
        executor_builds.get(),
        0,
        "no executor may be built for any host when preflight fails"
    );
    assert!(
        recorder.mutating(&[]).is_empty(),
        "a refused fleet must run NO remote command at all, probes included: {:?}",
        recorder.mutating(&[])
    );
}

#[test]
fn up_calls_the_preflight_gate_before_handing_off_to_run_up_with() {
    // #2269: checks the source order inside `run_up`, so moving the gate after the
    // `run_up_with` hand-off, or dropping it, fails here.
    let src = deploy_source();
    let up_body = src
        .split("fn run_up(")
        .nth(1)
        .and_then(|s| s.split("fn run_rollback(").next())
        .expect("run_up body present");

    let gate_at = up_body
        .find("refuse_if_preflight_failed(&checks)")
        .expect("the preflight gate call present on the up path");
    let handoff_at = up_body
        .find("run_up_with(")
        .expect("the run_up_with hand-off present on the up path");

    assert!(
        gate_at < handoff_at,
        "run_up must call the preflight gate BEFORE handing off to run_up_with",
    );
}

#[test]
fn the_refusals_grade_the_configured_topology_not_the_narrowed_rollout() {
    // `--only` narrows which hosts a run touches, not the topology, so the refusal
    // keys on the configured count and `--only` cannot bypass it.
    let fleet = fleet_of(&["web-b"]);
    let recorder = fleet::test_support::FleetRecorder::new();
    let fixture = FleetFixture::new();
    let input = FleetUpInput {
        profile: "prod",
        app_name: "myapp",
        configured_host_count: 3,
        db: FleetDatabaseFacts {
            sqlite: true,
            ..FleetDatabaseFacts::default()
        },
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("`--only` must not defeat a topology refusal");
    assert!(
        matches!(&err, DeployError::Config(m) if m.contains("sqlite")),
        "expected the sqlite refusal, got: {err:?}"
    );
}

#[test]
fn auto_migrate_warns_for_a_fleet_and_stays_silent_for_one_host() {
    // A warning, not a refusal: with `auto_migrate` on, every host migrates at
    // boot, so hosts race mid-rollout and a checksum mismatch can crash-loop under
    // `Restart=on-failure`. A real hazard but not a certainty.
    let warning = fleet_auto_migrate_warning(3, Some(true), false)
        .expect("a fleet with auto_migrate on must be warned");
    assert!(
        warning.contains("auto_migrate") && warning.contains("#1621"),
        "the warning must name the key and the issue: {warning}"
    );
    assert!(
        warning.contains("boot") && warning.contains("crash loop"),
        "the warning must name the mechanism (boot races) and the symptom: {warning}"
    );

    // The back-compat alias is honoured, and `auto_migrate` overrides it, as at
    // runtime.
    assert!(fleet_auto_migrate_warning(3, None, true).is_some());
    assert!(
        fleet_auto_migrate_warning(3, Some(false), true).is_none(),
        "an explicit `auto_migrate = false` wins over the alias"
    );

    // Silent for a single host and when the app does not auto-migrate.
    assert!(fleet_auto_migrate_warning(1, Some(true), true).is_none());
    assert!(fleet_auto_migrate_warning(3, None, false).is_none());
}

#[test]
fn per_host_job_and_scheduler_backends_warn_for_a_fleet_and_stay_silent_for_one_host() {
    // `[jobs] backend` defaults to `local` and `[scheduler] backend` to
    // `in_process`. On N hosts that means N queues and N schedulers: work runs only
    // where it was enqueued, pending work dies with `drain-old`, `unique` and
    // `concurrency` stop holding fleet-wide, and every cron fires N times. A
    // warning, not a refusal: these are the defaults, so refusing would block every
    // existing single-host app from scaling out.
    let warning = fleet_shared_backend_warning(3, "local", true)
        .expect("a fleet on the in-process defaults must be warned");
    assert!(
        warning.contains("[jobs] backend")
            && warning.contains("[scheduler] backend")
            && warning.contains("#1621"),
        "the warning must name both keys and the issue: {warning}"
    );
    assert!(
        warning.to_lowercase().contains("per host") && warning.contains("drain"),
        "the warning must name the mechanism (a queue per host, drained away): {warning}"
    );

    // Each backend alone still warns, naming only the key that applies.
    let jobs_only = fleet_shared_backend_warning(2, "local", false)
        .expect("a per-host job queue alone must warn");
    assert!(
        jobs_only.contains("[jobs] backend") && !jobs_only.contains("[scheduler] backend"),
        "a durable scheduler must not be named as a problem: {jobs_only}"
    );
    let scheduler_only = fleet_shared_backend_warning(2, "postgres", true)
        .expect("a per-host scheduler alone must warn");
    assert!(
        scheduler_only.contains("[scheduler] backend")
            && !scheduler_only.contains("[jobs] backend"),
        "a durable job backend must not be named as a problem: {scheduler_only}"
    );

    // Silent for a single host, where the in-process defaults are right.
    assert!(fleet_shared_backend_warning(1, "local", true).is_none());
    // Silent for durable backends, whatever their case or padding.
    assert!(fleet_shared_backend_warning(5, "postgres", false).is_none());
    assert!(fleet_shared_backend_warning(5, " Redis ", false).is_none());
}

// ── `--only` (#1621) ─────────────────────────────────────────────────────

#[test]
fn only_selects_in_declaration_order_and_rejects_an_unknown_host() {
    // `[deploy] hosts` order is the rollout order, so the selection filters the
    // configured list rather than following flag order. An unknown name is a hard
    // error: guessing could deploy the wrong machine.
    let configured: Vec<String> = ["web-a", "web-b", "web-c"]
        .iter()
        .map(|h| (*h).to_owned())
        .collect();

    assert_eq!(
        select_hosts(&configured, &[]).expect("an empty selection is the whole fleet"),
        configured,
        "no `--only` must select the whole fleet, in order"
    );
    assert_eq!(
        select_hosts(&configured, &["web-c".to_owned(), "web-a".to_owned()])
            .expect("a valid selection resolves"),
        vec!["web-a".to_owned(), "web-c".to_owned()],
        "the selection must keep DECLARATION order, not flag order"
    );
    assert_eq!(
        select_hosts(&configured, &["web-b".to_owned(), "web-b".to_owned()])
            .expect("a repeated name is not an error"),
        vec!["web-b".to_owned()],
        "a repeated `--only` selects that host once"
    );

    let err = select_hosts(&configured, &["web-9".to_owned()])
        .expect_err("an unknown host must be refused");
    assert!(
        err.contains("web-9") && err.contains("--only"),
        "the error must quote the unmatched value and the flag: {err}"
    );
    for host in &configured {
        assert!(
            err.contains(host.as_str()),
            "the error must list the configured hosts so the operator can fix the \
                 typo: {err}"
        );
    }
}

#[test]
fn only_restricts_the_rollout_and_moves_the_migration_with_it() {
    // `--only web-b` touches web-b and nothing else, not even read-only probes, so
    // an excluded host's drifted marker cannot refuse a repair deploy aimed
    // elsewhere. Migrate placement is computed over the selected hosts, so web-b,
    // the first redeploy in this rollout, migrates.
    let selected = select_hosts(
        &["web-a", "web-b", "web-c"]
            .iter()
            .map(|h| (*h).to_owned())
            .collect::<Vec<_>>(),
        &["web-b".to_owned()],
    )
    .expect("web-b is in the configured fleet");
    let fleet = ResolvedFleet::from_targets(&resolved_defaults(), &selected);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-b");
    let fixture = FleetFixture::new();
    let input = FleetUpInput {
        profile: "prod",
        app_name: "myapp",
        configured_host_count: 3,
        ..fixture.input(&fleet)
    };

    run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect("a narrowed rollout deploys the selected host");

    assert_eq!(
        recorder.run_labels_for("web-b"),
        READ_ONLY_PROBES
            .iter()
            .copied()
            .chain(REDEPLOY_RUN_LABELS)
            .collect::<Vec<_>>(),
        "the selected host runs the full redeploy, migration included"
    );
    for skipped in ["web-a", "web-c"] {
        assert!(
            recorder.calls_for(skipped).is_empty(),
            "`--only` must not touch {skipped} at all — not even a read-only probe"
        );
    }
}

#[test]
fn a_narrowed_rollout_keeps_fleet_semantics_rather_than_the_single_host_path() {
    // The single-host path is for a config that declares one host. A three-host
    // fleet narrowed to one keeps fleet semantics, because the other hosts exist.
    // Proven by the error type: the fleet path returns a `FleetHalted` report.
    let fleet = fleet_of(&["web-b"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-b")
        .fail("web-b", "readiness-gate");
    let fixture = FleetFixture::new();
    let input = FleetUpInput {
        profile: "prod",
        app_name: "myapp",
        configured_host_count: 3,
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("the selected host's failure must fail the deploy");

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_host, "web-b");
    assert_eq!(halt.failed_step, "readiness-gate");
}

#[test]
fn a_narrowed_probe_refusal_still_names_its_host() {
    // Every site decides "single-host deploy?" with `is_single_host_deploy`, so a
    // three-host fleet narrowed to one keeps the `host {x}: ` prefix on a
    // probe-phase refusal.
    let narrowed = fleet_of(&["web-b"]);
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-b", "proxy-compat-probe", compatible_deploy_help())
        .script("web-b", "detect-current", redeploy_probe())
        .script("web-b", "probe-release-dir", "present");
    let fixture = FleetFixture::new();
    let input = FleetUpInput {
        profile: "prod",
        app_name: "myapp",
        configured_host_count: 3,
        ..fixture.input(&narrowed)
    };

    let narrowed_message = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("an existing release dir must refuse the rollout")
        .to_string();
    assert!(
        narrowed_message.contains("host web-b: release directory"),
        "a narrowed run keeps fleet attribution on probe refusals, got: \
             {narrowed_message}"
    );

    // …and a genuine one-host config gets no prefix.
    let single = fleet_of(&["web-b"]);
    let single_recorder = fleet::test_support::FleetRecorder::new()
        .script("web-b", "proxy-compat-probe", compatible_deploy_help())
        .script("web-b", "detect-current", redeploy_probe())
        .script("web-b", "probe-release-dir", "present");
    let single_message = run_up_with(&fixture.input(&single), |cfg| {
        Ok(single_recorder.executor(cfg))
    })
    .expect_err("an existing release dir must refuse the rollout")
    .to_string();
    assert!(
        !single_message.contains("host web-b: "),
        "a genuine single-host refusal must keep the unattributed pre-#1621 \
             text, got: {single_message}"
    );
    assert_eq!(
        narrowed_message.replace("host web-b: ", ""),
        single_message,
        "the two must differ ONLY by the attribution prefix"
    );
}

#[test]
fn a_narrowed_preflight_still_scopes_its_reachability_row() {
    // The same predicate governs the preflight report: a narrowed run's
    // `ssh_reachability` row names its host, and a genuine one-host config stays
    // unscoped.
    let config = preflight_config();
    let narrowed = ResolvedFleet::resolve(&fleet_cfg(&["web-2.example.test"]), "myapp")
        .expect("a narrowed fleet resolves");

    let scoped = collect_fleet_preflight(&config, &narrowed, 3);
    assert_eq!(
        scoped
            .iter()
            .filter(|check| check.name == SSH_REACHABILITY_CHECK)
            .map(|check| check.scope.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("web-2.example.test")],
        "a narrowed run must keep host attribution: {:?}",
        scoped
            .iter()
            .map(|c| (c.name, &c.scope))
            .collect::<Vec<_>>()
    );

    let genuine = collect_fleet_preflight(&config, &narrowed, 1);
    assert!(
        genuine.iter().all(|check| check.scope.is_none()),
        "a genuine one-host config must stay unscoped (AC-1): {:?}",
        genuine
            .iter()
            .map(|c| (c.name, &c.scope))
            .collect::<Vec<_>>()
    );
}

#[test]
fn no_rollback_freezes_the_fleet_instead_of_compensating() {
    // `--no-rollback` halts and leaves every host as it is for inspection. web-b
    // fails after its flip (a dropped transport at `drain-old`), so web-a and web-b
    // are on the new release and stay there.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = recorder.transport_fail("web-b", "drain-old");
    let fixture = FleetFixture::new();

    let err = run_up_with(&fixture.input_frozen(&fleet), |cfg| {
        Ok(recorder.executor(cfg))
    })
    .expect_err("a post-boundary failure must fail the deploy");

    let halt = fleet_halt_of(&err);
    assert_eq!(
        halt.still_on_new,
        vec!["web-a".to_owned(), "web-b".to_owned()],
        "a frozen fleet reports every host left on the new release"
    );
    assert!(
        halt.rolled_back.is_empty() && halt.torn_down.is_empty(),
        "freezing compensates NOTHING: {:?} / {:?}",
        halt.rolled_back,
        halt.torn_down
    );
    assert_eq!(
        recorder
            .positions_of("proxy-flip")
            .iter()
            .filter(|_| true)
            .count(),
        2,
        "exactly two flips happened (web-a's and web-b's cutovers) — no host was \
             flipped back"
    );
    assert!(
        !recorder
            .run_labels_for("web-a")
            .contains(&"restart-previous"),
        "a frozen rollout must not roll web-a back"
    );

    // The flag is wired to the seam this test drives.
    assert!(
        deploy_source().contains("auto_rollback: !options.no_rollback"),
        "`--no-rollback` must map to the `auto_rollback` driver seam"
    );
}

// ── Fleet-wide `deploy rollback` (#1621) ─────────────────────────────────

/// Script one host's previous-release marker for a fleet-wide rollback.
fn script_previous_release(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
) -> fleet::test_support::FleetRecorder {
    recorder.script(
        host,
        "resolve-previous",
        format!("prev:{PREVIOUS_RELEASE_DIR}\tblue\t3001"),
    )
}

/// Drive a fleet-wide rollback against a scripted recorder.
fn drive_fleet_rollback(
    fleet: &ResolvedFleet,
    recorder: &fleet::test_support::FleetRecorder,
) -> Result<(), DeployError> {
    let proxy = proxy::KamalProxyController::new(60);
    run_fleet_rollback_with(&[], fleet, &proxy, FLEET_PUBLIC_PORT, |cfg| {
        Ok(recorder.executor(cfg))
    })
}

// ── `deploy status` (#1621) ──────────────────────────────────────────────

/// Full five-section probe stdout: redeploy on blue, proxy serving blue,
/// public port 3000, TLS off, on `release`.
fn status_probe(release: &str) -> String {
    format!(
        "redeploy:blue\t3001\n\
             ---autumn-kamal-proxy-list---\n\
             Service   Host          Target            State    TLS\n\
             myapp     example.com   127.0.0.1:3001    running  no\n\
             ---autumn-kamal-proxy-unit---\n--http-port 3000\n\
             ---autumn-kamal-proxy-options---\n0\t\n\
             ---autumn-current-release---\n/srv/autumn/myapp/releases/{release}"
    )
}

/// Script a host's two read-only status probes.
/// The shared maintenance flag path a #1621 slot unit points
/// `AUTUMN_MAINTENANCE_FLAG_FILE` at for the `myapp` fleet fixtures — the
/// fourth `probe-host-status` section resolves to it on a healthy host.
const STATUS_SHARED_FLAG: &str = "/srv/autumn/myapp/shared/autumn-maintenance.json";

fn script_status(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
    release: &str,
    ready: &str,
    maintenance: bool,
) -> fleet::test_support::FleetRecorder {
    recorder
        .script(host, "detect-current", status_probe(release))
        .script(
            host,
            "probe-host-status",
            format!(
                "{ready}\n---autumn-host-status---\n{flag}\n---autumn-host-status---\n\
                     deployed\t2026-07-14T12:00:03Z\n---autumn-host-status---\n\
                     {STATUS_SHARED_FLAG}\n{flag}",
                flag = if maintenance { "maintenance-on" } else { "" }
            ),
        )
}

/// `script_status`, but with an explicit last-deploy marker body (AC-6's third
/// fact) — `""` scripts a host whose marker is absent/unreadable.
fn script_status_last_deploy(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
    release: &str,
    last_deploy: &str,
) -> fleet::test_support::FleetRecorder {
    recorder
        .script(host, "detect-current", status_probe(release))
        .script(
            host,
            "probe-host-status",
            format!(
                "200\n---autumn-host-status---\n\n---autumn-host-status---\n{last_deploy}\n\
                     ---autumn-host-status---\n{STATUS_SHARED_FLAG}\n"
            ),
        )
}

fn drive_status(
    fleet: &ResolvedFleet,
    recorder: &fleet::test_support::FleetRecorder,
) -> Result<Vec<fleet::HostStatus>, DeployError> {
    collect_fleet_status(fleet, FLEET_PUBLIC_PORT, |cfg| Ok(recorder.executor(cfg)))
}

#[test]
fn fleet_status_reports_every_host_read_only_and_in_declaration_order() {
    // Operators reach for `deploy status` mid-incident, so it touches nothing,
    // reports every host, and keeps declaration order (the rollout order).
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_status(recorder, host, "20260714T120000Z", "200", false);
    }

    let statuses =
        drive_status(&fleet, &recorder).expect("a read-only status never fails the command");

    assert_eq!(
        statuses.iter().map(|s| s.host.as_str()).collect::<Vec<_>>(),
        hosts.to_vec(),
        "status must keep `[deploy] hosts` order"
    );
    for host in hosts {
        assert_eq!(
            recorder.run_labels_for(host),
            vec!["detect-current", "probe-host-status"],
            "{host}: status must run ONLY the two read-only probes"
        );
    }
    assert!(
        recorder
            .mutating(&["detect-current", "probe-host-status"])
            .is_empty(),
        "`deploy status` must never mutate a host"
    );
    let report = fleet::fleet_drift(&statuses);
    assert!(!report.drifted(), "a converged fleet reports no drift");
}

#[test]
fn fleet_status_reports_an_unreachable_host_as_a_row_not_an_abort() {
    // A dropped SSH transport on host 2 must not abort the report: hosts 1 and 3
    // still answer. The unreachable host is a row with an unknown release and adds
    // no drift, since a network outage is not a deploy defect.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_status(recorder, "web-a", "r1", "200", false);
    recorder = script_status(recorder, "web-b", "r1", "200", false)
        .transport_fail("web-b", "detect-current");
    recorder = script_status(recorder, "web-c", "r1", "200", false);

    let statuses = drive_status(&fleet, &recorder).expect("status reports");
    assert_eq!(statuses.len(), 3, "every host gets a row");
    assert!(!statuses[1].reachable, "host 2 is reported unreachable");
    assert!(statuses[0].reachable && statuses[2].reachable);
    let report = fleet::fleet_drift(&statuses);
    assert!(
        !report.version_drift && report.state_drift.is_empty(),
        "an unreachable host must not manufacture drift: {report:?}"
    );
    assert_eq!(report.unknown_releases(), vec!["web-b"]);
}

#[test]
fn fleet_status_surfaces_version_drift_across_mixed_releases() {
    // Two hosts on different releases is the mixed fleet a rolling deploy exists
    // to avoid; `--strict` makes it alertable from cron.
    let hosts = ["web-a", "web-b"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_status(recorder, "web-a", "20260714T120000Z", "200", false);
    recorder = script_status(recorder, "web-b", "20260714T130000Z", "200", true);

    let statuses = drive_status(&fleet, &recorder).expect("status reports");
    let report = fleet::fleet_drift(&statuses);
    assert!(report.version_drift, "different releases are drift");
    assert_eq!(
        statuses[1].maintenance,
        exec::MaintenanceStatus::On,
        "the flag file is read per host"
    );
    assert!(
        statuses[1].ready_code == Some(200),
        "maintenance does NOT change readiness — the two are orthogonal"
    );

    let json = fleet_status_json(&statuses, &report);
    assert_eq!(json["version_drift"], serde_json::json!(true));
    assert_eq!(
        json["hosts"][0]["release"],
        serde_json::json!("20260714T120000Z")
    );
    assert_eq!(json["hosts"][1]["maintenance"], serde_json::json!(true));
    assert_eq!(json["hosts"][1]["ready"], serde_json::json!(200));
}

#[test]
fn status_reports_the_last_deploy_result_per_host() {
    // After a halted and compensated rollout every host reads back as a healthy,
    // converged fleet. `last deploy` is what shows the last deploy failed.
    let fleet = fleet_of(&["web-a", "web-b", "web-c"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder =
        script_status_last_deploy(recorder, "web-a", "r1", "rolled back\t2026-07-14T12:31:10Z");
    recorder = script_status_last_deploy(recorder, "web-b", "r1", "deployed\t2026-07-14T12:00:03Z");
    // A host that never completed a cutover, or whose marker is unreadable,
    // reports no result.
    recorder = script_status_last_deploy(recorder, "web-c", "r1", "");

    let statuses = drive_status(&fleet, &recorder).expect("status reports");
    assert_eq!(
        statuses[0].last_deploy.as_ref().map(|l| l.result.as_str()),
        Some("rolled back"),
    );
    assert_eq!(
        statuses[0]
            .last_deploy
            .as_ref()
            .and_then(|l| l.at.as_deref()),
        Some("2026-07-14T12:31:10Z"),
    );
    assert_eq!(
        statuses[1].last_deploy.as_ref().map(|l| l.result.as_str()),
        Some("deployed"),
    );
    assert_eq!(statuses[2].last_deploy, None);

    let report = fleet::fleet_drift(&statuses);
    // Reported, not counted as drift: the fleet is converged on r1, and a past
    // rollback as a standing alert would page forever.
    assert!(!report.drifted(), "a past rollback is not fleet drift");

    let rendered = fleet::fleet_status_lines(&statuses, &report).join("\n");
    assert!(
        rendered.contains("last deploy: rolled back 2026-07-14T12:31:10Z")
            && rendered.contains("last deploy: deployed 2026-07-14T12:00:03Z")
            && rendered.contains("last deploy: ?"),
        "every host's last-deploy cell must be rendered:\n{rendered}"
    );
    // The table states the column's limits: a pre-cutover failure never rewrites
    // the marker, so it is the host's last completed action, not a verdict on the
    // last rollout.
    assert!(
        rendered.contains(fleet::LAST_DEPLOY_SCOPE_NOTE),
        "the status table must state what `last deploy` does and does not know:\n{rendered}"
    );

    let json = fleet_status_json(&statuses, &report);
    assert_eq!(
        json["hosts"][0]["last_deploy"],
        serde_json::json!({ "result": "rolled back", "at": "2026-07-14T12:31:10Z" }),
    );
    assert_eq!(json["hosts"][2]["last_deploy"], serde_json::Value::Null);
}

#[test]
fn status_never_renders_a_green_marker_for_an_unready_host() {
    // #2273: curl's `000` (no answer) and a 503 both render `⚠️`, and neither is
    // drift.
    let fleet = fleet_of(&["web-a", "web-b", "web-c"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_status(recorder, "web-a", "r1", "200", false);
    recorder = script_status(recorder, "web-b", "r1", "503", false);
    recorder = script_status(recorder, "web-c", "r1", "000", false);

    let statuses = drive_status(&fleet, &recorder).expect("status reports");
    let report = fleet::fleet_drift(&statuses);
    assert!(!report.drifted(), "{:?}", report.state_drift);
    let rendered = fleet::fleet_status_lines(&statuses, &report).join("\n");
    let row = |host: &str| {
        rendered
            .lines()
            .find(|line| line.contains(host))
            .expect("every host has a row")
    };
    assert!(row("web-a").starts_with("  \u{2705}"), "{rendered}");
    for host in ["web-b", "web-c"] {
        assert!(row(host).starts_with("  \u{26A0}"), "{rendered}");
    }
}

#[test]
fn fleet_status_json_shape_is_stable_and_carries_no_secret() {
    // The repo's skills consume `--json`, so the field names are a contract.
    // Nothing here comes from a shell line or driver error, so no secret can reach
    // it.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    recorder = script_status(recorder, "web-a", "r1", "200", false);
    recorder = script_status(recorder, "web-b", "r1", "503", false);
    let statuses = drive_status(&fleet, &recorder).expect("status reports");
    let json = fleet_status_json(&statuses, &fleet::fleet_drift(&statuses));

    let host = &json["hosts"][0];
    for field in [
        "host",
        "reachable",
        "mode",
        "release",
        "live_slot",
        "ready",
        "maintenance",
        "proxy_port",
        "last_deploy",
        "drift",
    ] {
        assert!(
            host.get(field).is_some(),
            "the documented per-host field `{field}` must be present: {json}"
        );
    }
    for field in ["hosts", "version_drift", "state_drift", "drifted"] {
        assert!(
            json.get(field).is_some(),
            "the documented top-level field `{field}` must be present: {json}"
        );
    }
    assert_eq!(host["host"], serde_json::json!("web-a"));
    assert_eq!(host["mode"], serde_json::json!("deployed"));
    assert_eq!(json["hosts"][1]["ready"], serde_json::json!(503));
    let rendered = json.to_string();
    for secret in ["AUTUMN_SECURITY__SIGNING_SECRET", "postgres://", "curl"] {
        assert!(
            !rendered.contains(secret),
            "the status JSON must never carry `{secret}`: {rendered}"
        );
    }
}

// ── `deploy maintenance on|off` fan-out (#1621) ──────────────────────────

/// The remote paths a maintenance `on` writes on one host, per amendment A2.
const MAINTENANCE_SHARED_PATH: &str = "/srv/autumn/myapp/shared/autumn-maintenance.json";
const MAINTENANCE_LEGACY_PATH: &str = "/srv/autumn/myapp/releases/r1/tmp/autumn-maintenance.json";
/// The flag path a pre-#1621 unit resolves to when it is running a DIFFERENT
/// release than the one `current` names — the round-3 disagreement.
const MAINTENANCE_LIVE_UNIT_PATH: &str =
    "/srv/autumn/myapp/releases/r2/tmp/autumn-maintenance.json";

fn drive_maintenance(
    fleet: &ResolvedFleet,
    recorder: &fleet::test_support::FleetRecorder,
    verb: DeployAction,
    args: Option<&MaintenanceOnArgs>,
) -> Result<(), DeployError> {
    let port = StatusPort {
        port: FLEET_PUBLIC_PORT,
        degraded: None,
    };
    run_fleet_maintenance_with(fleet, &port, "prod", verb, args, |cfg| {
        Ok(recorder.executor(cfg))
    })
}

/// Script one host for the maintenance fan-out: the shared deploy probe, plus
/// the flag path that host's LIVE slot unit resolves to (`""` scripts a unit
/// that could not be read).
fn script_maintenance(
    recorder: fleet::test_support::FleetRecorder,
    host: &str,
    release: &str,
    unit_flag: &str,
) -> fleet::test_support::FleetRecorder {
    recorder
        .script(host, "detect-current", status_probe(release))
        .script(
            host,
            "detect-maintenance-flag",
            if unit_flag.is_empty() {
                String::new()
            } else {
                format!("{unit_flag}\n")
            },
        )
}

/// The remote paths `host` was asked to upload to, in order.
fn upload_paths(recorder: &fleet::test_support::FleetRecorder, host: &str) -> Vec<String> {
    recorder
        .calls_for(host)
        .iter()
        .filter_map(|call| match call {
            exec::test_support::RecordedCall::Upload { remote_path, .. } => {
                Some(remote_path.clone())
            }
            exec::test_support::RecordedCall::Run { .. } => None,
        })
        .collect()
}

#[test]
fn fleet_maintenance_on_writes_both_flag_paths_on_every_host() {
    // A pre-#1621 slot unit has no `AUTUMN_MAINTENANCE_FLAG_FILE`, so its runtime
    // polls the cwd-relative `{release_dir}/tmp/…`. Both paths are written: the
    // shared one for redeployed hosts, the release-scoped one for the rest.
    let hosts = ["web-a", "web-b"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_maintenance(recorder, host, "r1", MAINTENANCE_LEGACY_PATH);
    }

    let args = MaintenanceOnArgs {
        message: Some("Upgrading the database".to_owned()),
        readonly: true,
        ..MaintenanceOnArgs::default()
    };
    drive_maintenance(&fleet, &recorder, DeployAction::MaintenanceOn, Some(&args))
        .expect("every host accepts the write");

    for host in hosts {
        let paths = upload_paths(&recorder, host);
        assert!(
            paths.iter().any(|p| p == MAINTENANCE_SHARED_PATH),
            "{host} must get the shared (authoritative) flag: {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p == MAINTENANCE_LEGACY_PATH),
            "{host} must also get the release-scoped flag for pre-#1621 units: {paths:?}"
        );
        // The release-scoped `tmp/` dir may not exist yet.
        assert!(
            recorder
                .run_labels_for(host)
                .contains(&"maintenance-prepare-live-flag-dir"),
            "{host} must create the dir holding the running unit's flag before \
                 writing into it"
        );
    }
}

#[test]
fn fleet_maintenance_flag_is_written_0600_and_never_echoes_the_bypass_token() {
    // The flag body embeds the `--bypass-header` credential and the `--allow-ips`
    // list. The remote file and the local staging copy inherit the op's mode, so
    // 0644 would expose the token to every local account. The same `cfg.user`
    // (`User=` in `render_app_unit`) writes and reads it, so 0600 works, as for
    // the env file.
    let hosts = ["web-a", "web-b"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_maintenance(recorder, host, "r1", MAINTENANCE_LEGACY_PATH);
    }

    let args = MaintenanceOnArgs {
        message: Some("Upgrading the database".to_owned()),
        allow_ips: vec!["10.0.0.0/8".to_owned()],
        readonly: true,
        bypass_header: Some(("X-Dev-Bypass".to_owned(), "s3cr3t-bypass".to_owned())),
    };
    drive_maintenance(&fleet, &recorder, DeployAction::MaintenanceOn, Some(&args))
        .expect("every host accepts the write");

    for host in hosts {
        let uploads: Vec<(String, Option<u32>)> = recorder
            .calls_for(host)
            .iter()
            .filter_map(|call| match call {
                exec::test_support::RecordedCall::Upload { remote_path, mode } => {
                    Some((remote_path.clone(), *mode))
                }
                exec::test_support::RecordedCall::Run { .. } => None,
            })
            .collect();
        assert_eq!(
            uploads.len(),
            2,
            "{host} writes the shared and the release-scoped flag: {uploads:?}"
        );
        for (path, mode) in &uploads {
            assert_eq!(
                *mode,
                Some(0o600),
                "{host}: {path} carries the bypass token, so it must not be world-readable"
            );
        }
    }

    // The token must never ride in an op label or a rendered shell line.
    let calls_debug = format!("{:#?}", recorder.calls_for("web-a"));
    assert!(
        !calls_debug.contains("s3cr3t-bypass"),
        "the bypass token leaked into the recorded executor calls: {calls_debug}"
    );
}

#[test]
fn fleet_maintenance_on_writes_shared_only_when_no_release_is_promoted() {
    // A never-deployed host runs no slot unit, so the shared write is the whole
    // job and the next deploy installs a unit that honours it. Unlike the unproved
    // case, where a unit is serving, this is a success. Also covers an N = 1 fleet.
    let fleet = fleet_of(&["web-a"]);
    let recorder = fleet::test_support::FleetRecorder::new().script(
        "web-a",
        "detect-current",
        "first\n---autumn-kamal-proxy-list---\n",
    );

    drive_maintenance(
        &fleet,
        &recorder,
        DeployAction::MaintenanceOn,
        Some(&MaintenanceOnArgs::default()),
    )
    .expect("a shared-only write is a success, not a failure");

    let paths = upload_paths(&recorder, "web-a");
    assert_eq!(
        paths,
        vec![MAINTENANCE_SHARED_PATH.to_owned()],
        "only the shared flag can be written without a resolvable release"
    );
    assert!(
        !recorder
            .run_labels_for("web-a")
            .contains(&"maintenance-prepare-live-flag-dir"),
        "no running unit means no second flag dir to prepare"
    );
}

#[test]
fn fleet_maintenance_on_prepares_the_shared_flag_dir_before_uploading() {
    // #2280: on a never-deployed host `{app_dir}/shared` does not exist yet
    // (`prepare-dirs` runs only during a deploy), and scp does not create
    // destination parents. The dir is created before the shared write.
    let fleet = fleet_of(&["web-a"]);
    let recorder = fleet::test_support::FleetRecorder::new().script(
        "web-a",
        "detect-current",
        "first\n---autumn-kamal-proxy-list---\n",
    );

    drive_maintenance(
        &fleet,
        &recorder,
        DeployAction::MaintenanceOn,
        Some(&MaintenanceOnArgs::default()),
    )
    .expect("a shared-only write is a success, not a failure");

    let calls = recorder.calls_for("web-a");
    let mkdir_pos = calls
        .iter()
        .position(|call| {
            matches!(
                call,
                exec::test_support::RecordedCall::Run { label, shell }
                    if *label == "maintenance-prepare-shared-flag-dir"
                        && shell.contains("mkdir -p")
                        && shell.contains("/srv/autumn/myapp/shared")
            )
        })
        .expect("the shared flag's parent must be created before the upload");
    let upload_pos = calls
        .iter()
        .position(|call| {
            matches!(
                call,
                exec::test_support::RecordedCall::Upload { remote_path, .. }
                    if remote_path == MAINTENANCE_SHARED_PATH
            )
        })
        .expect("the shared flag is uploaded");
    assert!(
        mkdir_pos < upload_pos,
        "the shared dir is created BEFORE the shared flag is written"
    );
    assert_eq!(
        upload_paths(&recorder, "web-a"),
        vec![MAINTENANCE_SHARED_PATH.to_owned()],
        "only the shared flag can be written without a resolvable release"
    );
}

#[test]
fn fleet_maintenance_writes_the_flag_the_running_unit_polls_not_the_symlink_target() {
    // `current` and the running unit can disagree: if the proxy flip landed and
    // `commit-markers` did not, the symlink names the old release. A flag derived
    // from `current` would be one nothing polls. The path comes from the live
    // slot's unit, as the status probe reads it.
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_maintenance(
        fleet::test_support::FleetRecorder::new(),
        "web-a",
        "r1",
        MAINTENANCE_LIVE_UNIT_PATH,
    );

    drive_maintenance(
        &fleet,
        &recorder,
        DeployAction::MaintenanceOn,
        Some(&MaintenanceOnArgs::default()),
    )
    .expect("both writes land");

    assert_eq!(
        upload_paths(&recorder, "web-a"),
        vec![
            MAINTENANCE_SHARED_PATH.to_owned(),
            MAINTENANCE_LIVE_UNIT_PATH.to_owned(),
        ],
        "the shared flag first (A2), then the file the RUNNING unit polls — and \
             never the stale `current` target"
    );
}

#[test]
fn fleet_maintenance_on_fails_closed_when_the_running_units_flag_is_unproved() {
    // The live slot's unit could not be read, so the polled file is unproved. The
    // shared write still happens, but the host is not reported as maintained: a
    // pre-#1621 unit ignores the shared flag.
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_maintenance(fleet::test_support::FleetRecorder::new(), "web-a", "r1", "");

    let err = drive_maintenance(
        &fleet,
        &recorder,
        DeployAction::MaintenanceOn,
        Some(&MaintenanceOnArgs::default()),
    )
    .expect_err("an unproved live-unit flag must not exit 0");
    assert!(
        err.to_string().contains("1 of 1"),
        "the host counts as failed in the aggregate: {err}"
    );
    assert_eq!(
        upload_paths(&recorder, "web-a"),
        vec![MAINTENANCE_SHARED_PATH.to_owned()],
        "the shared flag is still written first; nothing is GUESSED for the rest"
    );
}

#[test]
fn fleet_maintenance_off_never_claims_to_clear_a_flag_it_cannot_locate() {
    // The mirror of the `on` case: `off` that cannot locate the polled file must
    // not report the host as un-maintained or guess a path from `current`.
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_maintenance(fleet::test_support::FleetRecorder::new(), "web-a", "r1", "");

    drive_maintenance(&fleet, &recorder, DeployAction::MaintenanceOff, None)
        .expect_err("an unproved live-unit flag must not exit 0");

    let shell = recorder
        .calls_for("web-a")
        .iter()
        .find_map(|call| match call {
            exec::test_support::RecordedCall::Run { label, shell }
                if *label == "maintenance-clear" =>
            {
                Some(shell.clone())
            }
            _ => None,
        })
        .expect("the shared flag is still cleared");
    assert!(
        shell.contains(MAINTENANCE_SHARED_PATH),
        "the shared flag is still removed: {shell}"
    );
    assert!(
        !shell.contains(MAINTENANCE_LEGACY_PATH),
        "a path derived from `current` must not be removed on a hunch: {shell}"
    );
}

#[test]
fn fleet_maintenance_row_says_the_running_units_flag_was_not_changed() {
    // A partially-changed host's row says both: the shared flag changed (so it can
    // be reversed by hand), and the file the running unit polls did not.
    let rendered = fleet::fleet_maintenance_summary_lines(
        &["web-a".to_owned()],
        &[fleet::MaintenanceOutcome::LiveUnitUnchanged {
            failed_step: "detect-maintenance-flag",
        }],
        true,
    )
    .join("\n");
    assert!(
        rendered.contains("detect-maintenance-flag"),
        "the row names the step that could not be proved:\n{rendered}"
    );
    assert!(
        rendered.contains("shared flag") && rendered.contains("RUNNING"),
        "the row must distinguish the shared flag from the running unit's:\n{rendered}"
    );
}

#[test]
fn fleet_maintenance_serializes_the_framework_wire_format() {
    // The CLI serializes `autumn_web::maintenance::MaintenanceConfig`, the struct
    // the runtime deserializes, so the two formats cannot drift.
    let args = MaintenanceOnArgs {
        message: Some("Upgrading".to_owned()),
        allow_ips: vec!["10.0.0.0/8".to_owned()],
        readonly: true,
        bypass_header: Some(("X-Bypass".to_owned(), "tok".to_owned())),
    };
    let body = maintenance_flag_body(&args);
    let parsed: autumn_web::maintenance::MaintenanceConfig =
        serde_json::from_str(&body).expect("the body must be a MaintenanceConfig");
    assert_eq!(parsed.message.as_deref(), Some("Upgrading"));
    assert!(parsed.readonly);
    assert_eq!(parsed.allow_ips, vec!["10.0.0.0/8"]);
    assert_eq!(
        parsed
            .bypass_header
            .as_ref()
            .map(|(n, v)| (n.as_str(), v.as_str())),
        Some(("X-Bypass", "tok"))
    );
}

#[test]
fn fleet_maintenance_off_removes_both_flag_paths() {
    let hosts = ["web-a", "web-b"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_maintenance(recorder, host, "r1", MAINTENANCE_LEGACY_PATH);
    }

    drive_maintenance(&fleet, &recorder, DeployAction::MaintenanceOff, None)
        .expect("every host clears cleanly");

    for host in hosts {
        let shell = recorder
            .calls_for(host)
            .iter()
            .find_map(|call| match call {
                exec::test_support::RecordedCall::Run { label, shell }
                    if *label == "maintenance-clear" =>
                {
                    Some(shell.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{host} must run the clear op"));
        assert!(
            shell.contains(MAINTENANCE_SHARED_PATH) && shell.contains(MAINTENANCE_LEGACY_PATH),
            "{host} must clear BOTH paths: {shell}"
        );
        assert!(
            shell.contains("rm -f"),
            "clearing an absent flag must not be an error: {shell}"
        );
        assert!(
            upload_paths(&recorder, host).is_empty(),
            "`off` writes nothing"
        );
    }
}

#[test]
fn fleet_maintenance_attempts_every_host_and_reports_the_ones_that_failed() {
    // Control-plane fan-out is best-effort-and-aggregate, unlike the rollout
    // driver. A partial `maintenance on` is not rolled back and does not stop at
    // the failed host: every host is attempted and named, and the command exits
    // non-zero.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_maintenance(recorder, host, "r1", MAINTENANCE_LEGACY_PATH);
    }
    recorder = recorder.fail_upload("web-b", MAINTENANCE_SHARED_PATH);

    let err = drive_maintenance(
        &fleet,
        &recorder,
        DeployAction::MaintenanceOn,
        Some(&MaintenanceOnArgs::default()),
    )
    .expect_err("a failed host must exit non-zero");
    let message = err.to_string();
    assert!(
        message.contains("1 of 3"),
        "the error must count the failures against the fleet: {message}"
    );

    for host in ["web-a", "web-c"] {
        assert!(
            upload_paths(&recorder, host)
                .iter()
                .any(|p| p == MAINTENANCE_SHARED_PATH),
            "{host} must still be attempted (and changed) after web-b failed"
        );
    }
    assert!(
        upload_paths(&recorder, "web-b")
            .iter()
            .any(|p| p == MAINTENANCE_SHARED_PATH),
        "the failing host is attempted too, not skipped"
    );
    // Nothing about the failure leaks a shell line or a remote message.
    for noise in ["scripted upload failure", "rm -f", "printf"] {
        assert!(
            !message.contains(noise),
            "the aggregate error must carry no remote detail: {message}"
        );
    }
}

#[test]
fn fleet_maintenance_rows_name_every_host_and_the_orthogonality_note() {
    // Every host is named with its outcome, so a partial change can be reversed.
    // The output always states that maintenance mode does not drain a host from
    // the LB, because assuming it does causes an outage.
    let rendered = fleet::fleet_maintenance_summary_lines(
        &["web-a".to_owned(), "web-b".to_owned(), "web-c".to_owned()],
        &[
            fleet::MaintenanceOutcome::Applied,
            fleet::MaintenanceOutcome::Failed {
                failed_step: "maintenance-write-shared",
            },
            fleet::MaintenanceOutcome::AppliedSharedOnly,
        ],
        true,
    )
    .join("\n");
    for host in ["web-a", "web-b", "web-c"] {
        assert!(rendered.contains(host), "every host is named:\n{rendered}");
    }
    assert!(
        rendered.contains(fleet::MAINTENANCE_DOES_NOT_DRAIN_NOTE),
        "the orthogonality note must be printed:\n{rendered}"
    );
    assert!(
        rendered.contains("maintenance-write-shared"),
        "a failure names its step label:\n{rendered}"
    );
    assert!(
        rendered.contains("Changed anyway: web-a, web-c"),
        "the hosts that DID change must be named so they can be reversed:\n{rendered}"
    );
}

#[test]
fn fleet_rollback_rolls_back_every_host_newest_first() {
    // `deploy rollback` on a `[deploy] hosts` config rolls back the whole fleet in
    // reverse declaration order, which shrinks the mixed window from the newest
    // end, as fleet compensation does.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_previous_release(recorder, host);
    }

    drive_fleet_rollback(&fleet, &recorder).expect("every host rolls back cleanly");

    for host in hosts {
        assert_eq!(
            recorder.run_labels_for(host),
            FLEET_ROLLBACK_RUN_LABELS.to_vec(),
            "{host} must run the UNCHANGED on-demand rollback sequence"
        );
    }
    let flips: Vec<usize> = hosts
        .iter()
        .map(|host| {
            recorder
                .index_of(host, "proxy-flip")
                .unwrap_or_else(|| panic!("{host} must flip back"))
        })
        .collect();
    assert!(
        flips[2] < flips[1] && flips[1] < flips[0],
        "hosts must roll back newest-first (web-c, web-b, web-a), got positions {flips:?}"
    );
}

#[test]
fn fleet_rollback_rolls_the_reachable_hosts_back_past_a_dead_peer() {
    // `deploy up` refuses the whole rollout when any host fails preflight. A
    // rollback is recovery, and the host that stopped answering SSH is often why
    // the operator is rolling back, so a hard gate would leave the healthy hosts on
    // the bad release.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in ["web-a", "web-c"] {
        recorder = script_previous_release(recorder, host);
    }
    // web-b failed the preflight TCP probe. It is not scripted, so the strict
    // recorder panics if the rollback so much as probes it.
    let checks = vec![
        PreflightCheck::fail(
            "ssh_reachability",
            "cannot reach web-b:22",
            "check the host",
        )
        .scoped(Some("web-b".to_owned())),
        PreflightCheck::pass("migrate_check", "ok"),
    ];
    let proxy = proxy::KamalProxyController::new(60);

    let err = run_fleet_rollback_with(&checks, &fleet, &proxy, FLEET_PUBLIC_PORT, |cfg| {
        Ok(recorder.executor(cfg))
    })
    .expect_err("a fleet that did not fully converge must exit non-zero");

    assert!(
        matches!(
            &err,
            DeployError::FleetRollbackFailed {
                not_rolled_back: 1,
                total: 3
            }
        ),
        "the unreachable host is reported as NOT rolled back, got: {err:?}"
    );
    for host in ["web-a", "web-c"] {
        assert_eq!(
            recorder.run_labels_for(host),
            FLEET_ROLLBACK_RUN_LABELS.to_vec(),
            "{host} is reachable and must be rolled back despite web-b being dead"
        );
    }
    assert!(
        recorder.run_labels_for("web-b").is_empty(),
        "an unreachable host must not be touched at all: {:?}",
        recorder.run_labels_for("web-b")
    );
}

#[test]
fn a_rollback_still_hard_gates_on_a_project_wide_preflight_failure() {
    // Only a per-host reachability row is survivable. A project-wide grader
    // describes the release being rolled back to, so it still hard-gates, as does
    // every check of a single-host rollback.
    let reachable_fleet = vec![
        PreflightCheck::fail(
            "ssh_reachability",
            "cannot reach web-b:22",
            "check the host",
        )
        .scoped(Some("web-b".to_owned())),
    ];
    assert_eq!(
        blocking_rollback_failures(&reachable_fleet, true),
        0,
        "a per-host reachability failure must not block the reachable hosts"
    );

    let mut project_wide = reachable_fleet;
    project_wide.push(PreflightCheck::fail(
        "migrate_check",
        "migrations do not compile",
        "fix them",
    ));
    assert_eq!(
        blocking_rollback_failures(&project_wide, true),
        1,
        "a project-wide grader still aborts the whole command"
    );

    // Every failure blocks a single-host rollback.
    let single = vec![PreflightCheck::fail(
        "ssh_reachability",
        "cannot reach web-a:22",
        "check the host",
    )];
    assert_eq!(
        blocking_rollback_failures(&single, false),
        1,
        "a single-host rollback must keep aborting before touching the server"
    );
    // …including when the row is scoped. A `--only`-narrowed rollback scopes its
    // row for attribution but runs the single-host path, which has no
    // skip-and-report step. The gate keys on the path, not on the scope.
    let narrowed = vec![
        PreflightCheck::fail(
            "ssh_reachability",
            "cannot reach web-b:22",
            "check the host",
        )
        .scoped(Some("web-b".to_owned())),
    ];
    assert_eq!(
        blocking_rollback_failures(&narrowed, false),
        1,
        "a narrowed single-host rollback must still abort before touching the server"
    );
}

#[test]
fn fleet_rollback_skips_a_host_with_no_previous_release_and_rolls_the_rest_back() {
    // A host never redeployed has nothing to roll back to. It is a reported skip
    // that does not stop the other hosts, but the command still exits non-zero:
    // a fleet where one host cannot follow the others is mixed.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in ["web-a", "web-c"] {
        recorder = script_previous_release(recorder, host);
    }
    recorder = recorder.script("web-b", "resolve-previous", "none");

    let err = drive_fleet_rollback(&fleet, &recorder)
        .expect_err("a fleet that did not fully converge must exit non-zero");
    assert!(
        matches!(
            &err,
            DeployError::FleetRollbackFailed {
                not_rolled_back: 1,
                total: 3
            }
        ),
        "exactly one host must be reported as un-rolled-back, got: {err:?}"
    );
    assert!(
        err.to_string().contains("no previous release"),
        "the error must explain the skipped case, not just count it: {err}"
    );

    assert_eq!(
        recorder.run_labels_for("web-b"),
        vec!["resolve-previous"],
        "a host with no previous release must be probed and then left ALONE"
    );
    for host in ["web-a", "web-c"] {
        assert_eq!(
            recorder.run_labels_for(host),
            FLEET_ROLLBACK_RUN_LABELS.to_vec(),
            "{host} must still roll back — a skip is not a halt"
        );
    }
}

#[test]
fn fleet_rollback_continues_past_a_failed_host_and_exits_non_zero() {
    // web-c's rollback fails at its readiness gate, and web-b and web-a are still
    // rolled back. The command exits non-zero with counts only, never a driver
    // message.
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_previous_release(recorder, host);
    }
    recorder = recorder.fail("web-c", "readiness-gate");

    let err = drive_fleet_rollback(&fleet, &recorder)
        .expect_err("a failed host must fail the fleet rollback");

    match &err {
        DeployError::FleetRollbackFailed {
            not_rolled_back,
            total,
        } => {
            assert_eq!((*not_rolled_back, *total), (1, 3));
        }
        other => panic!("expected a fleet-rollback failure, got: {other:?}"),
    }
    for host in ["web-a", "web-b"] {
        assert!(
            recorder.run_labels_for(host).contains(&"proxy-flip"),
            "{host} must still be rolled back after web-c failed"
        );
    }
    let rendered = format!("{err}\n{err:?}");
    for secret in [
        "postgres://",
        "topsecret",
        "AUTUMN_SECURITY__SIGNING_SECRET",
    ] {
        assert!(
            !rendered.contains(secret),
            "the fleet-rollback error must never carry `{secret}`: {rendered}"
        );
    }
}

#[test]
fn a_fleet_rollback_that_rolled_nothing_back_is_an_error() {
    // No host has a previous release, so nothing was rolled back. Exiting zero
    // would claim the fleet was rolled back.
    let hosts = ["web-a", "web-b"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = recorder.script(host, "resolve-previous", "none");
    }

    let err = drive_fleet_rollback(&fleet, &recorder)
        .expect_err("a rollback that rolled nothing back must not report success");
    assert!(
        matches!(
            &err,
            DeployError::FleetRollbackFailed {
                not_rolled_back: 2,
                total: 2
            }
        ),
        "expected all-hosts-unrolled, got: {err:?}"
    );
}

#[test]
fn operator_facing_fleet_error_text_carries_no_line_continuation_gutter() {
    // These messages are `\`-continued literals; a missing backslash bakes the
    // source indentation into the message as a run of spaces.
    assert_eq!(
        DeployError::DriftDetected.to_string(),
        "fleet drift detected \u{2014} the status table above names each host and reason \
             (`--strict` exits non-zero on drift so it can be alerted on)",
    );
    assert_eq!(
        DeployError::FleetMaintenanceFailed {
            verb: "on",
            failed: 1,
            total: 3,
        }
        .to_string(),
        "fleet maintenance on incomplete: 1 of 3 host(s) failed \u{2014} the table above \
             names the hosts that DID change, so they can be reversed by hand if the fleet \
             must stay consistent",
    );
    for rendered in [
        DeployError::DriftDetected.to_string(),
        DeployError::FleetMaintenanceFailed {
            verb: "off",
            failed: 2,
            total: 5,
        }
        .to_string(),
    ] {
        assert!(
            !rendered.contains("   "),
            "a run of spaces mid-sentence means a `\\` continuation was dropped: {rendered}",
        );
    }
}

// ── post-cutover bake (#3069) ────────────────────────────────────────────

/// 20 s at 10 s: a baseline and two samples. The limit is 1.44 % 5xx.
fn bake_policy() -> bake::BakePolicy {
    bake::BakePolicy {
        duration_secs: 20,
        interval_secs: 10,
        min_requests: 20,
        max_error_ppm: 14_400,
        latency: Vec::new(),
        source: "test".to_owned(),
        warnings: Vec::new(),
    }
}

/// A bake sample's stdout: `ok` 2xx and `errors` 5xx responses, then the
/// systemd restart count.
fn bake_metrics(ok: u64, errors: u64) -> String {
    format!(
        r#"{{"http":{{"latency_ms":{{"p50":1,"p95":2,"p99":3}},
            "by_status":{{"2xx":{ok},"3xx":0,"4xx":0,"5xx":{errors}}}}}}}
{}
0
"#,
        bake::RESTARTS_MARKER
    )
}

/// Script one host's bake samples, in order.
fn script_bake(
    mut recorder: fleet::test_support::FleetRecorder,
    host: &str,
    samples: &[(u64, u64)],
) -> fleet::test_support::FleetRecorder {
    for (index, (ok, errors)) in samples.iter().enumerate() {
        recorder = recorder.script_occurrence(
            host,
            bake::SAMPLE_LABEL,
            index + 1,
            bake_metrics(*ok, *errors),
        );
    }
    recorder
}

const HEALTHY_BAKE: [(u64, u64); 3] = [(10, 0), (110, 0), (210, 1)];
/// The injected spike: 40 new 5xx in the second window.
const SPIKED_BAKE: [(u64, u64); 3] = [(10, 0), (110, 0), (170, 40)];

#[test]
fn an_error_spike_during_the_bake_rolls_a_single_host_back() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a");
    let recorder = script_compensation(recorder, "web-a", "present");
    let recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a breached bake must fail the deploy");

    let DeployError::BakeFailed {
        host,
        reason,
        result,
        schema_note,
    } = &err
    else {
        panic!("expected BakeFailed, got {err:?}");
    };
    assert_eq!(host, "web-a");
    // 200 new responses, less the bake's own 2 metric requests.
    assert!(reason.contains("40 of 198 responses were 5xx"), "{reason}");
    assert_eq!(*result, BAKE_ROLLED_BACK);
    // A one-host deploy runs the migration, so the schema stays ahead.
    assert_eq!(*schema_note, Some(fleet::SINGLE_HOST_SCHEMA_AHEAD_NOTE));
    assert!(err.to_string().contains("was NOT rolled back"), "{err}");

    // The bake runs after the cutover, and the rollback after the bake.
    let flip = recorder.index_of("web-a", "proxy-flip").expect("cut over");
    let first_sample = recorder
        .index_of("web-a", bake::SAMPLE_LABEL)
        .expect("the bake sampled");
    let restart = recorder
        .index_of("web-a", "restart-previous")
        .expect("the host must be rolled back");
    assert!(flip < first_sample && first_sample < restart);
    let labels = recorder.run_labels_for("web-a");
    assert_eq!(
        labels.iter().filter(|l| **l == bake::SAMPLE_LABEL).count(),
        3,
        "the bake stops at the breach: {labels:?}"
    );
}

#[test]
fn a_bake_rollback_during_a_port_move_derives_the_legacy_port_from_the_old_port() {
    // The proxy is installed on port 80 and the new config asks for 3000, so
    // the cutover runs on the old port and the move follows it. The marker
    // has the legacy two-field form, so the rollback derives the previous
    // slot's port. It must use the old port (blue = 81), not the new one
    // (blue = 3001), where nothing listens.
    let fleet = fleet_of(&["web-a"]);
    let probe = "redeploy:blue\t81\n\
             ---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n"
        .to_owned();
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-a", "proxy-compat-probe", compatible_deploy_help())
        .script("web-a", "detect-current", probe)
        .script("web-a", "probe-release-dir", "absent")
        .script(
            "web-a",
            "resolve-previous",
            format!("prev:{PREVIOUS_RELEASE_DIR}\tblue"),
        )
        .script("web-a", "probe-rollback-target", "present");
    let recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a breached bake must fail the deploy");
    let DeployError::BakeFailed { result, .. } = &err else {
        panic!("expected BakeFailed, got {err:?}");
    };
    assert_eq!(*result, BAKE_ROLLED_BACK);

    let restart = recorder
        .index_of("web-a", "restart-previous")
        .expect("rolled back");
    let rollback: Vec<String> = recorder.calls_for("web-a")[restart..]
        .iter()
        .filter_map(|call| match call {
            exec::test_support::RecordedCall::Run { shell, .. } => Some(shell.clone()),
            exec::test_support::RecordedCall::Upload { .. } => None,
        })
        .collect();
    assert!(
        rollback.iter().any(|shell| shell.contains(":81")),
        "the rollback must target blue on the old port: {rollback:#?}"
    );
    assert!(
        rollback.iter().all(|shell| !shell.contains(":3001")),
        "the rollback must not derive the port from the new server.port: {rollback:#?}"
    );
}

#[test]
fn a_healthy_bake_completes_the_deploy() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a");
    let recorder = script_bake(recorder, "web-a", &HEALTHY_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect("a healthy bake passes");

    assert!(recorder.index_of("web-a", "restart-previous").is_none());
    let samples = recorder
        .run_labels_for("web-a")
        .into_iter()
        .filter(|l| *l == bake::SAMPLE_LABEL)
        .count();
    assert_eq!(samples, 3);
}

#[test]
fn the_bake_samples_the_new_release_on_its_slot_port() {
    // The live slot is blue (3001), so the new release is on green (3002).
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a");
    let recorder = script_bake(recorder, "web-a", &HEALTHY_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        metrics_path: "/ops/metrics",
        ..fixture.input(&fleet)
    };
    run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect("passes");
    let shell = recorder
        .calls_for("web-a")
        .into_iter()
        .find_map(|call| match call {
            exec::test_support::RecordedCall::Run { label, shell }
                if label == bake::SAMPLE_LABEL =>
            {
                Some(shell)
            }
            _ => None,
        })
        .expect("a sample");
    assert!(
        shell.contains("'http://127.0.0.1:3002/ops/metrics'"),
        "{shell}"
    );
    assert!(shell.contains("-H 'Host: app.example.com'"), "{shell}");
    assert!(shell.contains("'myapp-green.service'"), "{shell}");
}

#[test]
fn a_bake_breach_halts_the_fleet_and_rolls_back_every_host_on_the_new_release() {
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_compensation(recorder, "web-a", "present");
    recorder = script_compensation(recorder, "web-b", "present");
    recorder = script_bake(recorder, "web-a", &HEALTHY_BAKE);
    recorder = script_bake(recorder, "web-b", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg)))
        .expect_err("a breached bake must halt the rollout");

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_host, "web-b");
    assert_eq!(halt.failed_step, bake::BAKE_LABEL);
    assert_eq!(
        halt.rolled_back,
        vec!["web-a".to_owned(), "web-b".to_owned()]
    );
    assert!(halt.still_on_new.is_empty(), "{:?}", halt.still_on_new);
    let web_b = recorder
        .index_of("web-b", "restart-previous")
        .expect("web-b");
    let web_a = recorder
        .index_of("web-a", "restart-previous")
        .expect("web-a");
    assert!(web_b < web_a, "newest first");
    assert!(
        recorder
            .run_labels_for("web-c")
            .iter()
            .all(|l| !l.starts_with("start-")),
        "web-c must not be touched"
    );
}

#[test]
fn no_rollback_leaves_a_failed_bake_live_and_says_so() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a");
    let recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input_frozen(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("fails");

    assert!(
        matches!(err, DeployError::BakeFailed { result, .. } if result == BAKE_FROZEN),
        "{err:?}"
    );
    assert!(recorder.index_of("web-a", "restart-previous").is_none());
}

#[test]
fn a_failed_automatic_rollback_after_the_bake_is_reported() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a");
    let recorder =
        script_compensation(recorder, "web-a", "present").fail("web-a", "restart-previous");
    let recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("fails");

    assert!(
        matches!(err, DeployError::BakeFailed { result, schema_note: None, .. } if result == BAKE_ROLLBACK_FAILED),
        "{err:?}"
    );
}

#[test]
fn an_unsafe_rollback_after_the_bake_is_refused_and_reported() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a");
    // The previous release dir is gone, so the rollback refuses.
    let recorder = script_compensation(recorder, "web-a", "absent");
    let recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("fails");

    assert!(
        matches!(err, DeployError::BakeFailed { result, .. } if result == BAKE_ROLLBACK_REFUSED),
        "{err:?}"
    );
    assert!(recorder.index_of("web-a", "restart-previous").is_none());
}

#[test]
fn no_rollback_freezes_a_fleet_whose_bake_failed() {
    let hosts = ["web-a", "web-b", "web-c"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder = script_bake(recorder, "web-a", &HEALTHY_BAKE);
    recorder = script_bake(recorder, "web-b", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input_frozen(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("halts");

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_host, "web-b");
    assert_eq!(halt.failed_step, bake::BAKE_LABEL);
    assert!(halt.rolled_back.is_empty(), "{:?}", halt.rolled_back);
    assert_eq!(
        halt.still_on_new,
        vec!["web-a".to_owned(), "web-b".to_owned()]
    );
    assert!(recorder.positions_of("restart-previous").is_empty());
}

#[test]
fn a_host_degraded_by_a_port_rebind_still_bakes() {
    // web-a's port move rolls back, so web-a is Degraded on the new release.
    // Its bake must still run; here the bake fails and the fleet halts.
    let fleet = fleet_of(&["web-a", "web-b"]);
    let probe_a = "redeploy:blue\t81\n\
             ---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n"
        .to_owned();
    let recorder = fleet::test_support::FleetRecorder::new()
        .script("web-a", "proxy-compat-probe", compatible_deploy_help())
        .script("web-a", "detect-current", probe_a)
        .script("web-a", "probe-release-dir", "absent")
        .fail_on_occurrence("web-a", "proxy-restart-if-changed", 2);
    let recorder = script_compensation(recorder, "web-a", "present");
    let recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let recorder = script_redeploy(recorder, "web-b");
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("halts");

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_host, "web-a");
    assert_eq!(halt.failed_step, bake::BAKE_LABEL);
    assert!(recorder.index_of("web-a", bake::SAMPLE_LABEL).is_some());
    assert!(
        recorder
            .run_labels_for("web-b")
            .iter()
            .all(|l| !l.starts_with("start-"))
    );
}

#[test]
fn a_degraded_host_still_bakes() {
    // web-a cuts over, but its housekeeping step fails: it is Degraded and
    // serves the new release. Its bake must still run, and here it fails.
    let hosts = ["web-a", "web-b"];
    let fleet = fleet_of(&hosts);
    let mut recorder = fleet::test_support::FleetRecorder::new();
    for host in hosts {
        recorder = script_redeploy(recorder, host);
    }
    recorder =
        script_compensation(recorder, "web-a", "present").fail("web-a", "record-proxy-options");
    recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("halts");

    let halt = fleet_halt_of(&err);
    assert_eq!(halt.failed_host, "web-a");
    assert_eq!(halt.failed_step, bake::BAKE_LABEL);
    assert_eq!(halt.rolled_back, vec!["web-a".to_owned()]);
    assert!(
        halt.degraded
            .iter()
            .any(|(h, l)| h == "web-a" && *l == "record-proxy-options"),
        "the debris is still reported: {:?}",
        halt.degraded
    );
    assert!(
        recorder
            .run_labels_for("web-b")
            .iter()
            .all(|l| !l.starts_with("start-"))
    );
}

#[test]
fn a_first_deploy_skips_the_bake() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_first_deploy(fleet::test_support::FleetRecorder::new(), "web-a");
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect("first deploy passes");

    assert!(recorder.index_of("web-a", bake::SAMPLE_LABEL).is_none());
}

#[test]
fn the_bake_in_prod_needs_a_trusted_host() {
    let mut config = AutumnConfig {
        profile: Some("prod".to_owned()),
        ..AutumnConfig::default()
    };
    assert!(matches!(
        resolve_bake_policy(&config, Some(30)),
        Err(DeployError::Config(message)) if message.contains("[security.trusted_hosts]")
    ));
    // No bake, no check.
    assert!(resolve_bake_policy(&config, None).expect("off").is_none());
    config.security.trusted_hosts.hosts = vec!["app.example.com".to_owned()];
    assert!(
        resolve_bake_policy(&config, Some(30))
            .expect("ok")
            .is_some()
    );
    config.security.trusted_hosts.hosts = vec!["*".to_owned()];
    assert!(
        resolve_bake_policy(&config, Some(30))
            .expect("ok")
            .is_some()
    );
}

#[test]
fn a_degraded_single_host_bakes_and_reports_the_bake() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a")
        .fail("web-a", "record-proxy-options");
    let recorder = script_compensation(recorder, "web-a", "present");
    let recorder = script_bake(recorder, "web-a", &SPIKED_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("fails");

    assert!(
        matches!(err, DeployError::BakeFailed { result, .. } if result == BAKE_ROLLED_BACK),
        "{err:?}"
    );
    assert!(recorder.index_of("web-a", "restart-previous").is_some());
}

#[test]
fn a_degraded_single_host_with_a_good_bake_keeps_the_housekeeping_error() {
    let fleet = fleet_of(&["web-a"]);
    let recorder = script_redeploy(fleet::test_support::FleetRecorder::new(), "web-a")
        .fail("web-a", "record-proxy-options");
    let recorder = script_bake(recorder, "web-a", &HEALTHY_BAKE);
    let fixture = FleetFixture::new();
    let policy = bake_policy();
    let input = FleetUpInput {
        bake: Some(&policy),
        ..fixture.input(&fleet)
    };

    let err = run_up_with(&input, |cfg| Ok(recorder.executor(cfg))).expect_err("fails");

    assert!(matches!(err, DeployError::Exec(_)), "{err:?}");
    assert!(recorder.index_of("web-a", bake::SAMPLE_LABEL).is_some());
    assert!(recorder.index_of("web-a", "restart-previous").is_none());
}

#[test]
fn the_bake_policy_comes_from_config_slos_and_the_flag() {
    let mut config = AutumnConfig::default();
    assert!(resolve_bake_policy(&config, None).expect("ok").is_none());
    let policy = resolve_bake_policy(&config, Some(30))
        .expect("ok")
        .expect("on");
    assert_eq!(policy.duration_secs, 30);
    assert_eq!(policy.max_error_ppm, bake::DEFAULT_MAX_ERROR_PPM);

    config.slo = vec![autumn_web::slo::SloConfig {
        name: "availability".to_owned(),
        objective: 99.9,
        sli: autumn_web::slo::SliKind::Availability,
        route: None,
        threshold_ms: None,
        description: None,
    }];
    let policy = resolve_bake_policy(&config, Some(30))
        .expect("ok")
        .expect("on");
    assert_eq!(policy.max_error_ppm, 14_400);

    // A bad SLO is a config error only when the bake is on.
    config.slo[0].objective = 100.0;
    assert!(resolve_bake_policy(&config, None).expect("off").is_none());
    assert!(matches!(
        resolve_bake_policy(&config, Some(30)),
        Err(DeployError::Config(message)) if message.contains("[[slo]] availability")
    ));
}
