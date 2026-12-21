//! Host preparation: provisioning the proxy binary.

use super::*;

// ── Host preparation: provisioning the proxy binary (#1607) ──────────────

#[test]
fn a_compatible_host_needs_no_preparation_and_is_never_touched() {
    // Host prep is probe-gated: a host with a working kamal-proxy runs the read-only
    // probe and nothing else, so no binary is replaced under a live proxy.
    let exec = RecordingExecutor::new().with_stdout("proxy-compat-probe", compatible_deploy_help());
    assert_eq!(
        assess_proxy_readiness(&proxy(), &exec, ProxyProvisioning::Auto)
            .expect("a compatible host passes"),
        ProxyReadiness::Ready
    );
    assert_eq!(exec.run_labels(), vec!["proxy-compat-probe"]);
}

#[test]
fn a_bare_host_is_assessed_as_needing_preparation_without_being_mutated() {
    // The assessment stays read-only so the fleet's all-hosts probe phase touches
    // nothing; the install runs as an op at the head of that host's own turn.
    let exec = RecordingExecutor::new(); // empty capture → no binary
    assert_eq!(
        assess_proxy_readiness(&proxy(), &exec, ProxyProvisioning::Auto)
            .expect("a bare host is preparable"),
        ProxyReadiness::NeedsInstall
    );
    assert_eq!(
        exec.run_labels(),
        vec!["proxy-compat-probe"],
        "assessing a host must not mutate it"
    );
}

#[test]
fn host_prep_never_replaces_a_working_but_drifted_binary() {
    // A binary that responds with drifted flags is someone's working install, possibly
    // shared with another app on the host. Replacing it is not ours to do.
    let drifted = compatible_deploy_help().replace("--drain-timeout", "--drain-window");
    let exec = RecordingExecutor::new().with_stdout("proxy-compat-probe", drifted);
    let err = assess_proxy_readiness(&proxy(), &exec, ProxyProvisioning::Auto)
        .expect_err("CLI drift must fail closed");
    assert!(matches!(err, DeployExecError::ProxyIncompatible { .. }));
}

#[test]
fn host_prep_can_be_declined_and_then_says_exactly_what_to_install() {
    // An operator who provisions kamal-proxy themselves sets
    // `[deploy] install_proxy = false`; the deploy must then fail with the
    // manual remedy rather than touching their host.
    let exec = RecordingExecutor::new(); // empty capture → no binary
    let err = assess_proxy_readiness(&proxy(), &exec, ProxyProvisioning::Disabled)
        .expect_err("a missing binary with host prep declined must fail closed");
    let DeployExecError::ProxyIncompatible { message } = err else {
        panic!("expected ProxyIncompatible");
    };
    assert!(
        message.contains("install_proxy"),
        "names the opt-out that is in force: {message}"
    );
    assert!(
        message.contains(crate::deploy::proxy::KAMAL_PROXY_KNOWN_GOOD_VERSION),
        "names the version to install: {message}"
    );
}

#[test]
fn a_controller_that_cannot_prepare_a_host_reports_the_missing_binary() {
    // A controller with a compat probe but no installer (it expects its binary
    // to arrive some other way) must not silently pass a host with none.
    struct NoInstallerController(crate::deploy::proxy::KamalProxyController);
    impl ProxyController for NoInstallerController {
        fn ensure_installed_ops(&self, public_port: u16) -> Vec<DeployOp> {
            self.0.ensure_installed_ops(public_port)
        }
        fn route_op(&self, service: &str, upstream: &str) -> DeployOp {
            self.0.route_op(service, upstream)
        }
        fn flip_op(&self, service: &str, new_upstream: &str) -> DeployOp {
            self.0.flip_op(service, new_upstream)
        }
        fn deregister_op(&self, service: &str) -> DeployOp {
            self.0.deregister_op(service)
        }
        fn compat_probe(&self) -> Option<crate::deploy::proxy::ProxyCompatProbe> {
            self.0.compat_probe()
        }
        // binary_install_ops() uses the trait default → None.
    }
    let exec = RecordingExecutor::new();
    let err = assess_proxy_readiness(
        &NoInstallerController(proxy()),
        &exec,
        ProxyProvisioning::Auto,
    )
    .expect_err("a controller that cannot prepare a host must fail closed");
    assert!(matches!(err, DeployExecError::ProxyIncompatible { .. }));
}

#[test]
fn reconcile_uses_proxy_slot_and_warns_on_disagreement() {
    // Marker says green, but the proxy is serving blue (127.0.0.1:3001 with
    // public 3000 → blue). The proxy is authoritative: plan from blue, repair
    // the marker, and warn loudly.
    let list = proxy_list_serving("myapp", 3001);
    let decision = reconcile_live_slot(SLOT_GREEN, &list, "myapp", 3000);
    assert_eq!(decision.live_slot, SLOT_BLUE);
    assert!(decision.repair, "a genuine disagreement repairs the marker");
    let warn = decision.warn.expect("disagreement warns");
    assert!(
        warn.contains("drift") && warn.contains(SLOT_GREEN) && warn.contains(SLOT_BLUE),
        "warn names the disagreement: {warn}"
    );
    // Planning from the reconciled slot puts the candidate on the idle green slot.
    let plan = SlotPlan::redeploy(3000, decision.live_slot);
    assert_eq!(plan.live_slot, SLOT_BLUE);
    assert_eq!(plan.candidate_slot, SLOT_GREEN);
    assert_eq!(plan.candidate_port, 3002);

    let cfg = resolved();
    let op = live_slot_marker_repair_op(&cfg, decision.live_slot, 3000);
    match op {
        DeployOp::Run(cmd) => {
            assert_eq!(cmd.label, LIVE_SLOT_REPAIR_LABEL);
            assert!(
                cmd.shell.contains(SLOT_BLUE) && cmd.shell.contains("3001"),
                "repair op writes the proxy slot+port: {}",
                cmd.shell
            );
        }
        other => panic!("repair should be a Run op, got {other:?}"),
    }
}

#[test]
fn reconcile_agreement_keeps_marker_without_warn_or_repair() {
    // Proxy serves green (127.0.0.1:3002, public 3000) and the marker agrees.
    let list = proxy_list_serving("myapp", 3002);
    let decision = reconcile_live_slot(SLOT_GREEN, &list, "myapp", 3000);
    assert_eq!(decision.live_slot, SLOT_GREEN);
    assert!(!decision.repair, "agreement never repairs");
    assert!(decision.warn.is_none(), "agreement never warns");
}

#[test]
fn reconcile_falls_back_to_marker_on_absent_or_unclear_proxy_signal() {
    // Each keeps the marker slot, with no repair and no warn.
    let cases: &[(&str, &str)] = &[
        ("empty output", ""),
        (
            "service absent from the list",
            "Service   Target\nother   127.0.0.1:3001\n",
        ),
        (
            "target has no loopback port (unparseable)",
            "Service   Target\nmyapp   example.com:3001\n",
        ),
        (
            "loopback port maps to neither slot (public+3)",
            "Service   Target\nmyapp   127.0.0.1:3003\n",
        ),
        (
            "trailing junk after the port is not partially parsed",
            "Service   Target\nmyapp   127.0.0.1:3001x\n",
        ),
    ];
    for (name, list) in cases {
        let decision = reconcile_live_slot(SLOT_BLUE, list, "myapp", 3000);
        assert_eq!(
            decision.live_slot, SLOT_BLUE,
            "fall back keeps marker: {name}"
        );
        assert!(!decision.repair, "no repair on unclear signal: {name}");
        assert!(decision.warn.is_none(), "no warn on unclear signal: {name}");
    }
}

#[test]
fn reconcile_falls_back_when_the_service_is_ambiguous() {
    // Service listed twice (with conflicting targets) → ambiguous → fall back
    // to the marker, no repair, no warn.
    let list = "Service   Target\n\
                    myapp   127.0.0.1:3001\n\
                    myapp   127.0.0.1:3002\n";
    let decision = reconcile_live_slot(SLOT_GREEN, list, "myapp", 3000);
    assert_eq!(decision.live_slot, SLOT_GREEN, "ambiguous → keep marker");
    assert!(!decision.repair);
    assert!(decision.warn.is_none());

    // Two DIFFERENT loopback ports in a SINGLE row is also ambiguous.
    let two_ports = "Service   Target             Prev\n\
                         myapp   127.0.0.1:3001   127.0.0.1:3002\n";
    let decision = reconcile_live_slot(SLOT_GREEN, two_ports, "myapp", 3000);
    assert_eq!(decision.live_slot, SLOT_GREEN);
    assert!(!decision.repair);
    assert!(decision.warn.is_none());
}

#[test]
fn proxy_live_target_port_extracts_the_observed_upstream_port() {
    // The observed port is returned even when it maps to no slot under the current
    // public port (#2071): blue still binds 3001 but the public port is now 5000.
    let list = proxy_list_serving("myapp", 3001);
    assert_eq!(proxy_live_target_port(&list, "myapp"), Some(3001));
    // `proxy_live_slot` reports None here: the observed port is the only signal that
    // survives a `server.port` change.
    assert_eq!(proxy_live_slot(&list, "myapp", 5000), None);
    // Under the matching public port it still maps to the slot as before.
    assert_eq!(proxy_live_slot(&list, "myapp", 3000), Some(SLOT_BLUE));

    // Unclear signals → None (mirrors proxy_live_slot's fall-back conditions):
    // service absent, listed twice, no target, two different ports, empty name.
    assert_eq!(proxy_live_target_port(&list, "other"), None);
    assert_eq!(proxy_live_target_port(&list, ""), None);
    let twice = format!(
        "{}{}",
        proxy_list_serving("myapp", 3001),
        "myapp   x   127.0.0.1:3002\n"
    );
    assert_eq!(proxy_live_target_port(&twice, "myapp"), None);
    let two_ports = "Service   Target             Prev\n\
                         myapp   127.0.0.1:3001   127.0.0.1:3002\n";
    assert_eq!(proxy_live_target_port(two_ports, "myapp"), None);
    assert_eq!(proxy_live_target_port("", "myapp"), None);
}

#[test]
fn reconcile_scopes_strictly_to_the_target_service_name() {
    // Rows match on the exact service field: `myapp-staging` serving blue must not
    // reconcile the `myapp` marker.
    let list = "Service          Target\n\
                    myapp-staging   127.0.0.1:3001\n";
    let decision = reconcile_live_slot(SLOT_GREEN, list, "myapp", 3000);
    assert_eq!(
        decision.live_slot, SLOT_GREEN,
        "substring service not matched"
    );
    assert!(!decision.repair);
    assert!(decision.warn.is_none());
}

#[test]
fn slot_plan_puts_candidate_on_the_idle_slot() {
    let plan = SlotPlan::redeploy(3000, SLOT_BLUE);
    assert_eq!(plan.candidate_slot, SLOT_GREEN);
    assert_eq!(plan.candidate_port, 3002);
    assert_eq!(plan.live_slot, SLOT_BLUE);
    assert_eq!(plan.live_port, 3001);
    // The candidate never binds the public port.
    assert_ne!(plan.candidate_port, plan.public_port);

    let flipped = SlotPlan::redeploy(3000, SLOT_GREEN);
    assert_eq!(flipped.candidate_slot, SLOT_BLUE);
    assert_eq!(flipped.candidate_port, 3001);

    let first = SlotPlan::first(3000);
    assert_eq!(first.candidate_slot, SLOT_BLUE);
    assert_eq!(first.candidate_port, 3001);
}

#[test]
fn env_file_op_is_0600_and_never_echoes_the_secret() {
    let secret_body = "AUTUMN_SECURITY__SIGNING_SECRET=super-secret-signing-value\n\
                           AUTUMN_DATABASE__URL=postgres://u:p@db/app\n";
    let ops = sample_ops(Secret::new(secret_body));

    let env_op = ops
        .iter()
        .find(|op| op.label() == "write-env")
        .expect("write-env op present");
    match env_op {
        DeployOp::WriteFile { mode, contents, .. } => {
            assert_eq!(*mode, Some(0o600), "env file must be mode 0600 (AC-5)");
            assert!(
                matches!(contents, FileContents::Secret(_)),
                "env file contents must be a Secret"
            );
        }
        other => panic!("write-env should be a WriteFile op, got {other:?}"),
    }

    let debug = format!("{ops:#?}");
    assert!(
        !debug.contains("super-secret-signing-value"),
        "secret leaked into ops Debug output"
    );
    assert!(
        !debug.contains("postgres://u:p@db/app"),
        "db url leaked into ops Debug output"
    );

    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("run ok");
    let calls_debug = format!("{:#?}", exec.calls());
    assert!(
        !calls_debug.contains("super-secret-signing-value"),
        "secret leaked into recorded executor calls"
    );
}

/// #1952: the project config manifest is uploaded into the per-release dir
/// at 0600 on a FIRST deploy (coupled to the binary), so the app loads the
/// intended config instead of silent built-in defaults and a rollback reads
/// the rolled-back release's own manifest.
#[test]
fn first_deploy_uploads_config_manifest_to_release_at_0600() {
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let base_path = format!("{RELEASE_DIR}/autumn.toml");
    let base = ops
        .iter()
        .find(|op| {
            matches!(op, DeployOp::UploadFile { label: "upload-config", remote_path, .. }
                    if *remote_path == base_path)
        })
        .expect("base autumn.toml is uploaded to the release dir");
    match base {
        DeployOp::UploadFile { mode, .. } => {
            assert_eq!(
                *mode,
                Some(0o600),
                "config manifest must be owner-only 0600"
            );
        }
        other => panic!("upload-config should be an UploadFile op, got {other:?}"),
    }
    let sibling_path = format!("{RELEASE_DIR}/autumn-prod.toml");
    assert!(
        ops.iter().any(|op| matches!(
            op,
            DeployOp::UploadFile { label: "upload-config", remote_path, mode: Some(0o600), .. }
                if *remote_path == sibling_path
        )),
        "profile sibling autumn-prod.toml is uploaded to the release dir"
    );
    let cfg_idx = ops
        .iter()
        .position(|op| op.label() == "upload-config")
        .expect("upload-config present");
    let reload_idx = ops
        .iter()
        .position(|op| op.label() == "daemon-reload")
        .expect("daemon-reload present");
    assert!(
        cfg_idx < reload_idx,
        "config is uploaded before daemon-reload"
    );
}

/// #1952: the manifest is re-uploaded on every redeploy into the per-release
/// dir so the server config always matches the shipped binary.
#[test]
fn cutover_uploads_config_manifest_to_release_at_0600() {
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let base_path = format!("{RELEASE_DIR}/autumn.toml");
    assert!(
        ops.iter().any(|op| matches!(
            op,
            DeployOp::UploadFile { label: "upload-config", remote_path, mode: Some(0o600), .. }
                if *remote_path == base_path
        )),
        "redeploy re-uploads autumn.toml to the release dir at 0600"
    );
}

/// #1952: with no manifests to ship, no upload-config op is emitted (the loud
/// operator warning is handled at the call site, not in the op list).
#[test]
fn no_manifest_means_no_config_upload_op() {
    let cfg = resolved();
    let plan = SlotPlan::first(3000);
    let unit =
        crate::deploy::render_app_unit(&cfg, RELEASE_DIR, plan.candidate_port, plan.candidate_slot);
    let ops = first_deploy_ops(
        &cfg,
        &proxy(),
        &unit,
        Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"),
        Path::new("/local/target/release/myapp"),
        &[],
        RELEASE_ID,
        &plan,
        MigrateStep::Run,
    );
    assert!(
        !ops.iter().any(|op| op.label() == "upload-config"),
        "no manifest → no upload-config op"
    );
}

#[test]
fn secret_debug_and_display_are_redacted() {
    let secret = Secret::new("hunter2");
    assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
    assert_eq!(format!("{secret}"), "<redacted>");
    // The value is still recoverable for the file write.
    assert_eq!(secret.expose(), "hunter2");
}

#[test]
fn ssh_and_scp_argv_are_built_correctly() {
    // The liveness options bound every call: `SshExecutor::run` has no timeout and the
    // preflight is a bare TCP connect, so a host that accepts TCP and hangs the SSH
    // handshake would block the deploy forever. Assert the exact argv, never
    // `contains`, so any change to the option set is deliberate.
    let target = SshTarget::new("203.0.113.10", "deploy", 2222).expect("valid target");

    let ssh = ssh_argv(&target, "systemctl daemon-reload");
    assert_eq!(
        ssh,
        vec![
            "-p".to_owned(),
            "2222".to_owned(),
            "-o".to_owned(),
            "BatchMode=yes".to_owned(),
            "-o".to_owned(),
            "StrictHostKeyChecking=accept-new".to_owned(),
            "-o".to_owned(),
            "ConnectTimeout=10".to_owned(),
            "-o".to_owned(),
            "ServerAliveInterval=15".to_owned(),
            "-o".to_owned(),
            "ServerAliveCountMax=4".to_owned(),
            // `--` ends the options, so the destination is never an option.
            "--".to_owned(),
            "deploy@203.0.113.10".to_owned(),
            "systemctl daemon-reload".to_owned(),
        ]
    );

    let scp = scp_argv(
        &target,
        Path::new("/local/target/release/myapp"),
        "/srv/autumn/myapp/releases/r1/myapp",
    );
    assert_eq!(
        scp,
        vec![
            // scp uses -P (uppercase) for the port, not ssh's -p.
            "-P".to_owned(),
            "2222".to_owned(),
            "-o".to_owned(),
            "BatchMode=yes".to_owned(),
            "-o".to_owned(),
            "StrictHostKeyChecking=accept-new".to_owned(),
            // scp forwards -o to its ssh transport, so uploads get the same liveness
            // options.
            "-o".to_owned(),
            "ConnectTimeout=10".to_owned(),
            "-o".to_owned(),
            "ServerAliveInterval=15".to_owned(),
            "-o".to_owned(),
            "ServerAliveCountMax=4".to_owned(),
            "--".to_owned(),
            "/local/target/release/myapp".to_owned(),
            "deploy@203.0.113.10:/srv/autumn/myapp/releases/r1/myapp".to_owned(),
        ]
    );
}

#[test]
fn argv_ends_options_before_every_operand() {
    // `ssh` and `scp` read an operand that starts with `-` as an option.
    // `--` must come after the fixed options and before the first operand.
    let target = SshTarget::new("203.0.113.10", "deploy", 22).expect("valid target");
    let ssh = ssh_argv(&target, "-oProxyCommand=x");
    let end = ssh
        .iter()
        .position(|a| a == "--")
        .expect("ssh argv has `--`");
    assert_eq!(&ssh[end + 1..], ["deploy@203.0.113.10", "-oProxyCommand=x"]);

    let scp = scp_argv(&target, Path::new("-oProxyCommand=x"), "/srv/a");
    let end = scp
        .iter()
        .position(|a| a == "--")
        .expect("scp argv has `--`");
    assert_eq!(
        &scp[end + 1..],
        ["-oProxyCommand=x", "deploy@203.0.113.10:/srv/a"]
    );
}

#[test]
fn scp_argv_brackets_an_ipv6_host() {
    // `scp` splits `host:path` at the first `:`. An IPv6 host needs brackets.
    let target = SshTarget::new("2001:db8::1", "deploy", 22).expect("valid target");
    let scp = scp_argv(&target, Path::new("/local/app"), "/srv/app");
    assert_eq!(
        scp.last().map(String::as_str),
        Some("deploy@[2001:db8::1]:/srv/app")
    );
    let ssh = ssh_argv(&target, "true");
    assert!(ssh.contains(&"deploy@2001:db8::1".to_owned()), "{ssh:?}");
}

#[test]
fn ssh_target_refuses_option_shaped_user_and_host() {
    let bad = "-oProxyCommand=touch /tmp/pwned";
    assert_eq!(
        SshTarget::new("203.0.113.10", bad, 22),
        Err(SshIdentError::InvalidUser(bad.to_owned()))
    );
    assert_eq!(
        SshTarget::new(bad, "deploy", 22),
        Err(SshIdentError::InvalidHost(bad.to_owned()))
    );
}

#[test]
fn from_resolved_validates_user_and_host() {
    let bad = "-oProxyCommand=touch /tmp/pwned";
    let good = resolved();
    let target = SshTarget::from_resolved(&good)
        .expect("valid config")
        .expect("host is set");
    assert_eq!(target.host.as_str(), "203.0.113.10");
    assert_eq!(target.user.as_str(), "root");

    let no_host = ResolvedDeployConfig {
        host: None,
        ..good.clone()
    };
    assert_eq!(SshTarget::from_resolved(&no_host), Ok(None));

    let bad_user = ResolvedDeployConfig {
        user: bad.to_owned(),
        ..good.clone()
    };
    assert!(matches!(
        SshTarget::from_resolved(&bad_user),
        Err(SshIdentError::InvalidUser(_))
    ));
    let bad_host = ResolvedDeployConfig {
        host: Some(bad.to_owned()),
        ..good
    };
    assert!(matches!(
        SshTarget::from_resolved(&bad_host),
        Err(SshIdentError::InvalidHost(_))
    ));
}

#[test]
fn preflight_failure_aborts_before_any_executor_call() {
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    let checks = vec![
        PreflightCheck::pass("signing_secret", "ok"),
        PreflightCheck::fail("ssh_reachability", "no target host configured", "set host"),
    ];

    let err = execute_first_deploy(&checks, &ops, &[], &exec)
        .expect_err("failing preflight must abort the deploy");
    assert!(
        matches!(err, DeployExecError::PreflightAborted { failed: 1 }),
        "expected PreflightAborted, got {err:?}"
    );
    assert!(
        exec.calls().is_empty(),
        "no remote call may run when preflight fails: {:?}",
        exec.calls()
    );
}

#[test]
fn passing_preflight_runs_the_full_sequence() {
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    let checks = vec![PreflightCheck::pass("ssh_reachability", "reachable")];
    execute_first_deploy(&checks, &ops, &[], &exec).expect("all checks pass → deploy runs");
    // 2 proxy ops + 12 first-deploy ops + 2 config uploads (autumn.toml and
    // autumn-prod.toml) + 1 proxy route = 17.
    assert_eq!(exec.calls().len(), 17, "the full op sequence should run");
}

#[test]
fn readiness_timeout_surfaces_a_command_failure() {
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    // The fake fails the readiness gate as a real host would on timeout.
    let exec = RecordingExecutor::failing_on("readiness-gate");
    let err = run_ops(&ops, &exec).expect_err("readiness timeout must fail the deploy");
    assert!(
        matches!(
            err,
            DeployExecError::CommandFailed {
                label: "readiness-gate",
                ..
            }
        ),
        "expected a readiness-gate CommandFailed, got {err:?}"
    );
    assert!(
        !exec.run_labels().contains(&"proxy-route"),
        "proxy must not be routed after a failed readiness gate"
    );
}
