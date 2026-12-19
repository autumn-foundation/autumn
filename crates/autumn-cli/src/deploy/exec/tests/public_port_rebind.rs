//! Live public-port rebind.

use super::*;

// --- Live public-port rebind (#2073) -------------------------------------

#[test]
fn public_port_rebind_ops_threads_the_target_port_live_loopback_and_release_id() {
    // A thin wrapper over `refresh_installed_ops`, bound to the target public port and the
    // live release's loopback port instead of the cutover's `plan` fields.
    let cfg = resolved();
    let options = ProxyServiceOptions {
        tls: false,
        host: None,
    };
    let ops = public_port_rebind_ops(&cfg, &proxy(), RELEASE_ID, 3002, &options, 8080);
    assert_eq!(ops.len(), 4, "snapshot + write-unit + install + restart");

    let DeployOp::Run(snapshot) = &ops[0] else {
        panic!("op 0 must be the snapshot Run op");
    };
    assert!(
        snapshot
            .shell
            .contains(&format!("autumn-kamal-proxy-portmove-{RELEASE_ID}.sha256")),
        "the snapshot path is keyed on release_id, in its OWN scratch namespace \
             (distinct from the cutover's own durability-refresh snapshot): {}",
        snapshot.shell,
    );

    let DeployOp::WriteFile {
        contents: FileContents::Plain(unit),
        ..
    } = &ops[1]
    else {
        panic!("op 1 must re-write the proxy unit");
    };
    assert!(
        unit.contains("--http-port 8080\n"),
        "the rewritten unit binds the TARGET public port: {unit}"
    );

    let DeployOp::Run(restart) = &ops[3] else {
        panic!("op 3 must be proxy-restart-if-changed");
    };
    assert!(
        restart.shell.contains("--target '127.0.0.1:3002'"),
        "the re-register targets the NOW-LIVE release's loopback port: {}",
        restart.shell,
    );
}

#[test]
fn public_port_rebind_ops_threads_tls_and_host_through_the_reregister() {
    // The rebind carries the live release's own TLS/host. This only checks that the
    // wrapper forwards `reregister_options`; the #2074 TLS tests cover the mechanism.
    let cfg = resolved();
    let options = ProxyServiceOptions {
        tls: true,
        host: Some("app.example.com".to_owned()),
    };
    let controller = crate::deploy::proxy::KamalProxyController::new(60)
        .with_tls_host(Some("app.example.com".to_owned()));
    let ops = public_port_rebind_ops(&cfg, &controller, RELEASE_ID, 3002, &options, 8080);
    let DeployOp::Run(restart) = &ops[3] else {
        panic!("op 3 must be proxy-restart-if-changed");
    };
    assert!(
        restart.shell.contains("--host 'app.example.com' --tls"),
        "the phase-4 re-register carries the release's own TLS/host: {}",
        restart.shell,
    );
}

#[test]
fn execute_public_port_rebind_succeeds_without_touching_rollback() {
    let cfg = resolved();
    let options = ProxyServiceOptions {
        tls: false,
        host: None,
    };
    let ops = public_port_rebind_ops(&cfg, &proxy(), RELEASE_ID, 3002, &options, 8080);
    let rollback = public_port_rebind_ops(&cfg, &proxy(), RELEASE_ID, 3002, &options, 80);
    let exec = RecordingExecutor::new();

    execute_public_port_rebind(&ops, &rollback, 80, 8080, &exec)
        .expect("a healthy rebind succeeds");

    assert_eq!(
        exec.run_labels(),
        vec![
            "proxy-snapshot-unit",
            "proxy-install",
            "proxy-restart-if-changed"
        ],
        "a healthy rebind runs only the forward ops, never the rollback"
    );
}

#[test]
fn execute_public_port_rebind_rolls_back_to_the_old_port_on_failure() {
    let cfg = resolved();
    let options = ProxyServiceOptions {
        tls: false,
        host: None,
    };
    let ops = public_port_rebind_ops(&cfg, &proxy(), RELEASE_ID, 3002, &options, 8080);
    let rollback = public_port_rebind_ops(&cfg, &proxy(), RELEASE_ID, 3002, &options, 80);
    // Only the first `proxy-restart-if-changed` fails: the new port cannot bind, but
    // the rollback's restart (same label) rebinds the old one.
    let exec = RecordingExecutor::new().failing_on_occurrence("proxy-restart-if-changed", 1);

    let err = execute_public_port_rebind(&ops, &rollback, 80, 8080, &exec)
        .expect_err("a failed rebind must roll back");
    match err {
        PublicPortRebindError::RolledBack {
            old_port,
            new_port,
            failed_step,
            ..
        } => {
            assert_eq!(old_port, 80);
            assert_eq!(new_port, 8080);
            assert_eq!(failed_step, "proxy-restart-if-changed");
        }
        other @ PublicPortRebindError::RollbackFailed { .. } => {
            panic!("expected RolledBack, got {other:?}")
        }
    }
    assert_eq!(
        exec.run_labels(),
        vec![
            "proxy-snapshot-unit",
            "proxy-install",
            "proxy-restart-if-changed",
            "proxy-snapshot-unit",
            "proxy-install",
            "proxy-restart-if-changed",
        ],
        "a rolled-back rebind runs the forward attempt then the full rollback"
    );
}

#[test]
fn execute_public_port_rebind_reports_when_the_rollback_itself_fails() {
    let cfg = resolved();
    let options = ProxyServiceOptions {
        tls: false,
        host: None,
    };
    let ops = public_port_rebind_ops(&cfg, &proxy(), RELEASE_ID, 3002, &options, 8080);
    let rollback = public_port_rebind_ops(&cfg, &proxy(), RELEASE_ID, 3002, &options, 80);
    // Both the forward and the rollback restart fail: the public bind is unknown.
    let exec = RecordingExecutor::failing_on("proxy-restart-if-changed");

    let err = execute_public_port_rebind(&ops, &rollback, 80, 8080, &exec)
        .expect_err("a doubly-failed rebind must report RollbackFailed");
    match err {
        PublicPortRebindError::RollbackFailed {
            old_port,
            new_port,
            failed_step,
            ..
        } => {
            assert_eq!(old_port, 80);
            assert_eq!(new_port, 8080);
            assert_eq!(failed_step, "proxy-restart-if-changed");
        }
        other @ PublicPortRebindError::RolledBack { .. } => {
            panic!("expected RollbackFailed, got {other:?}")
        }
    }
}

#[test]
fn resolve_rollback_target_reads_the_marker_not_the_mtime_newest_dir() {
    // The target comes from the previous-release marker, not an `ls -1dt` mtime scan:
    // a release with a newer mtime than the one the marker names must be ignored.
    let cfg = resolved();
    let marker_a = "/srv/autumn/myapp/releases/20260101T000000Z"; // older, but the marker
    let exec = RecordingExecutor::new()
        .with_stdout("resolve-previous", format!("prev:{marker_a}\tgreen\t3002"));
    let target =
        resolve_rollback_target(&cfg, 3000, &exec).expect("marker names a previous release");
    assert_eq!(target.release_dir, marker_a, "dir comes from the marker");
    assert_eq!(
        target.slot, SLOT_GREEN,
        "slot comes from the SAME marker line"
    );
    assert_eq!(
        target.port, 3002,
        "port is read from the SAME marker line, not re-derived"
    );
    let probe = exec.shell_for("resolve-previous").expect("probe ran");
    assert!(
        probe.contains("/srv/autumn/myapp/shared/previous-release"),
        "the probe reads the previous-release marker: {probe}"
    );
    assert!(
        !probe.contains("ls -1dt"),
        "the mtime scan must be gone: {probe}"
    );
}

#[test]
fn resolve_rollback_target_absent_marker_degrades_to_no_previous() {
    // A deployment predating the marker, or one right after a first deploy (which
    // clears it), has none: the probe emits `none`.
    let cfg = resolved();
    let exec = RecordingExecutor::new().with_stdout("resolve-previous", "none");
    let err = resolve_rollback_target(&cfg, 3000, &exec)
        .expect_err("an absent marker must error, not crash");
    assert!(
        matches!(err, DeployExecError::NoPreviousRelease),
        "expected NoPreviousRelease, got {err:?}"
    );
}

#[test]
fn rollback_uses_the_persisted_port_not_the_current_config() {
    // The previous release's port comes from the marker (the port it was rendered with),
    // not `slot_app_port(current server.port, slot)`. The blue release bound 3001 under
    // public 3000; the current public port is 4000, so re-deriving would give 4001.
    let cfg = resolved();
    let current_public = 4000; // server.port changed since the previous deploy
    let derived_now = slot_app_port(current_public, SLOT_BLUE);
    assert_eq!(derived_now, 4001, "re-derivation would give the WRONG port");
    let exec = RecordingExecutor::new().with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tblue\t3001",
    );
    let target =
        resolve_rollback_target(&cfg, current_public, &exec).expect("previous release resolves");
    assert_eq!(
        target.port, 3001,
        "RollbackTarget.port is the MARKER's port, not the re-derived one"
    );
    assert_ne!(
        target.port, derived_now,
        "the persisted port must win over the current-config derivation"
    );

    let ops = rollback_ops(&cfg, &proxy(), &target);
    run_ops(&ops, &exec).expect("recording executor never fails");
    let flip = exec.shell_for("proxy-flip").expect("flip ran");
    assert!(
        flip.contains("--target '127.0.0.1:3001'") && !flip.contains("4001"),
        "flip targets the persisted port, not the re-derived one: {flip}"
    );
    let gate = exec.shell_for("readiness-gate").expect("gate ran");
    assert!(
        gate.contains("127.0.0.1:3001/ready") && !gate.contains("4001"),
        "readiness re-probe uses the persisted port: {gate}"
    );
    let restart = exec.shell_for("restart-previous").expect("restart ran");
    assert!(
        restart.contains("systemctl enable 'myapp-blue.service'")
            && restart.contains("systemctl restart 'myapp-blue.service'"),
        "restart force-relaunches the previous slot unit: {restart}"
    );
}

#[test]
fn resolve_rollback_target_without_port_field_falls_back_to_derived() {
    // A marker written before the port field existed (`{dir}\t{slot}`) still parses.
    let cfg = resolved();
    let exec = RecordingExecutor::new().with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tblue",
    );
    let target =
        resolve_rollback_target(&cfg, 3000, &exec).expect("legacy 2-field marker still parses");
    assert_eq!(target.slot, SLOT_BLUE);
    assert_eq!(
        target.port,
        slot_app_port(3000, SLOT_BLUE),
        "a portless marker falls back to the derived port"
    );
}

#[test]
fn rollback_with_no_previous_release_errors() {
    let cfg = resolved();
    let exec = RecordingExecutor::new().with_stdout("resolve-previous", "none");
    let err =
        resolve_rollback_target(&cfg, 3000, &exec).expect_err("no previous release must error");
    assert!(
        matches!(err, DeployExecError::NoPreviousRelease),
        "expected NoPreviousRelease, got {err:?}"
    );
    let labels = exec.run_labels();
    assert_eq!(labels, vec!["resolve-previous"], "only the probe may run");
    assert!(!labels.contains(&"proxy-flip"), "no flip");
    assert!(
        !labels.contains(&"commit-markers"),
        "current not repointed (commit-markers never ran)"
    );
    assert!(
        !labels.iter().any(|l| l.starts_with("teardown")),
        "nothing torn down"
    );
}

#[test]
fn first_deploy_readiness_failure_tears_down_candidate_no_previous() {
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let cfg = resolved();
    let plan = SlotPlan::first(3000);
    let teardown = first_deploy_teardown_ops(&cfg, RELEASE_ID, &plan);
    let exec = RecordingExecutor::failing_on("readiness-gate");
    let checks = vec![PreflightCheck::pass("ssh_reachability", "ok")];
    let err = execute_first_deploy(&checks, &ops, &teardown, &exec)
        .expect_err("first-deploy readiness failure must fail the deploy");
    assert!(
        matches!(
            err,
            DeployExecError::FirstDeployTornDown {
                failed_step: "readiness-gate",
                ..
            }
        ),
        "expected FirstDeployTornDown at readiness-gate, got {err:?}"
    );
    let labels = exec.run_labels();
    assert!(!labels.contains(&"proxy-route"), "no route on failed gate");
    let td_unit = exec
        .shell_for("teardown-candidate-unit")
        .expect("teardown-candidate-unit ran");
    assert!(
        td_unit.contains("disable --now 'myapp-blue.service'"),
        "teardown stops+disables the first-deploy (blue) slot unit: {td_unit}"
    );
}

#[test]
fn first_deploy_teardown_unlinks_current_and_marker() {
    // A failed first deploy must also undo the `current` symlink and the live-slot
    // marker, or the next `deploy up` sees `-L current` and takes the redeploy path with
    // nothing serving.
    let cfg = resolved();
    let plan = SlotPlan::first(3000);
    let teardown = first_deploy_teardown_ops(&cfg, RELEASE_ID, &plan);
    let labels: Vec<&str> = teardown.iter().map(DeployOp::label).collect();
    // The candidate teardown, plus the marker cleanup, plus the `torn down` last-deploy
    // record (see `first_deploy_teardown_records_the_torn_down_result`).
    assert_eq!(
        labels,
        vec![
            "teardown-candidate-unit",
            "teardown-candidate-dir",
            "teardown-current-symlink",
            "teardown-slot-markers",
            "teardown-last-deploy",
        ],
        "first-deploy teardown must also clean current + markers: {labels:?}"
    );

    let exec = RecordingExecutor::new();
    run_teardown(&teardown, &exec);
    let rm_current = exec
        .shell_for("teardown-current-symlink")
        .expect("teardown-current-symlink ran");
    assert!(
        rm_current.contains("rm -f '/srv/autumn/myapp/current'"),
        "teardown unlinks the current symlink: {rm_current}"
    );
    let rm_markers = exec
        .shell_for("teardown-slot-markers")
        .expect("teardown-slot-markers ran");
    assert!(
        rm_markers.contains("/srv/autumn/myapp/shared/live-slot")
            && rm_markers.contains("/srv/autumn/myapp/shared/previous-release"),
        "teardown removes the live-slot and previous-release markers: {rm_markers}"
    );
}

#[test]
fn first_deploy_teardown_never_touches_the_proxy_route() {
    // The fleet driver (`compensate_teardown`) removes the proxy route as its own step
    // (#2270); this chain is app-only.
    let cfg = resolved();
    let plan = SlotPlan::first(3000);
    let teardown = first_deploy_teardown_ops(&cfg, RELEASE_ID, &plan);
    let labels: Vec<&str> = teardown.iter().map(DeployOp::label).collect();
    assert!(
        !labels.iter().any(|l| l.contains("proxy")),
        "this chain must never run a proxy op: {labels:?}"
    );
}

#[test]
fn first_deploy_teardown_records_the_torn_down_result() {
    // A first-deploy teardown leaves nothing installed, so `shared/last-deploy` must not
    // keep saying `deployed <ts>`. It records `torn down` instead of deleting the marker:
    // an absent marker renders `last deploy: ?`, like a host never deployed, and would
    // hide that this host was taken down on purpose.
    let cfg = resolved();
    let plan = SlotPlan::first(3000);
    let teardown = first_deploy_teardown_ops(&cfg, RELEASE_ID, &plan);
    let exec = RecordingExecutor::new();
    run_teardown(&teardown, &exec);

    let shell = exec
        .shell_for("teardown-last-deploy")
        .expect("teardown-last-deploy ran");
    assert!(
        shell.contains("printf '%s\\t%s' 'torn down'")
            && shell.contains("date -u +%Y-%m-%dT%H:%M:%SZ"),
        "the teardown must record `torn down` plus a UTC timestamp: {shell}"
    );
    assert!(
        shell.contains("mv -f \"$rtmp\" '/srv/autumn/myapp/shared/last-deploy'"),
        "it must land on the same marker `deploy status` reads: {shell}"
    );
    assert!(
        !shell.contains("'deployed'"),
        "a torn-down host must never claim a successful deploy: {shell}"
    );
    // Advisory: `compensate_teardown` runs these through `run_ops`, so a failing marker
    // write would turn a clean compensation into `CompensationFailed`.
    assert!(
        shell.contains("|| true; }"),
        "the teardown's last-deploy write must never be able to fail the op: {shell}"
    );

    // It runs last, so it only claims a completed teardown: if an earlier op fails,
    // `run_ops` stops and the host keeps its previous record.
    let labels: Vec<&str> = teardown.iter().map(DeployOp::label).collect();
    assert_eq!(
        labels.last().copied(),
        Some("teardown-last-deploy"),
        "the last-deploy record must be the final teardown op: {labels:?}"
    );
}

#[test]
fn redeploy_teardown_leaves_current_and_markers_intact() {
    // The old release still serves after a candidate teardown, so its markers stay.
    let teardown = sample_teardown_ops();
    let labels: Vec<&str> = teardown.iter().map(DeployOp::label).collect();
    assert_eq!(
        labels,
        vec!["teardown-candidate-unit", "teardown-candidate-dir"],
        "redeploy teardown is candidate-only: {labels:?}"
    );
    assert!(
        !labels.contains(&"teardown-current-symlink"),
        "redeploy teardown must not unlink current: {labels:?}"
    );
    assert!(
        !labels.contains(&"teardown-slot-markers"),
        "redeploy teardown must not remove the live-slot marker: {labels:?}"
    );
    assert!(
        !labels.contains(&"teardown-last-deploy"),
        "redeploy teardown must not rewrite the last-deploy marker — the previous \
             release is still serving: {labels:?}"
    );
}

#[test]
fn prune_keeps_exactly_keep_releases() {
    let cfg = resolved();
    assert_eq!(cfg.keep_releases, 3, "default keep_releases");
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("run ok");
    let prune = exec.shell_for("prune").expect("prune ran");
    // `tail -n +4` keeps the newest 3 non-protected release dirs and deletes the rest.
    assert!(
        prune.contains("ls -1dt */") && prune.contains("tail -n +4"),
        "prune must keep exactly keep_releases (3): {prune}"
    );
    assert!(
        prune.contains("/srv/autumn/myapp/releases"),
        "prune operates on the releases dir: {prune}"
    );
}

#[test]
fn prune_preserves_current_and_previous_targets() {
    // Prune excludes the releases `current` and the previous-release marker point at, so
    // a rollback target that is old by mtime is never pruned.
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("run ok");
    let prune = exec.shell_for("prune").expect("prune ran");

    assert!(
        prune.contains("readlink -f '/srv/autumn/myapp/current'"),
        "prune resolves the current symlink target: {prune}"
    );
    assert!(
        prune.contains("cut -f1 '/srv/autumn/myapp/shared/previous-release'"),
        "prune reads the previous-release marker dir field: {prune}"
    );
    // Exclusion runs before the count bound (`tail`), so protected dirs survive
    // regardless of mtime.
    let exclude = prune.find("grep -vxF \"$cur\"");
    let exclude_prev = prune.find("grep -vxF \"$prev\"");
    let tail = prune.find("tail -n +");
    assert!(
        exclude.is_some() && exclude_prev.is_some(),
        "prune excludes both protected basenames: {prune}"
    );
    assert!(
        exclude < tail && exclude_prev < tail,
        "protected exclusions precede the keep-count bound: {prune}"
    );
}

// Linux-only, not `cfg(unix)`: it uses `std::os::unix::fs::symlink` and GNU
// `touch -d @epoch`, which BSD `touch` on macOS rejects. The deploy target is Ubuntu.
#[cfg(target_os = "linux")]
#[test]
fn prune_shell_protects_current_and_previous_dirs_end_to_end() {
    // Runs the generated prune shell on a real tree: `current` names the newest dir and
    // the marker the oldest. Both survive; an old unprotected dir is removed.
    let root = std::env::temp_dir().join(format!(
        "autumn-prune-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let releases = root.join("releases");
    let shared = root.join("shared");
    std::fs::create_dir_all(&releases).expect("mk releases");
    std::fs::create_dir_all(&shared).expect("mk shared");

    // mtime newest -> oldest: cur_new, stale_new, stale_old, prev_old.
    let dirs = [
        ("prev_old", 100u64), // oldest, PROTECTED via marker
        ("stale_old", 200),   // unprotected, should be REMOVED
        ("stale_new", 300),   // unprotected, newest non-protected -> kept
        ("cur_new", 400),     // newest, PROTECTED via current symlink
    ];
    for (name, mtime) in dirs {
        let d = releases.join(name);
        std::fs::create_dir(&d).expect("mk release dir");
        // Explicit mtimes make the newest-first order deterministic without sleeping.
        let ok = std::process::Command::new("touch")
            .arg("-m")
            .arg("-d")
            .arg(format!("@{mtime}"))
            .arg(&d)
            .status()
            .expect("run touch")
            .success();
        assert!(ok, "touch must set mtime");
    }

    let current = root.join("current");
    std::os::unix::fs::symlink(releases.join("cur_new"), &current).expect("symlink current");
    let marker = shared.join("previous-release");
    std::fs::write(
        &marker,
        format!("{}\tblue", releases.join("prev_old").display()),
    )
    .expect("write marker");

    // keep=1 bounds the NON-protected set to its single newest (stale_new),
    // so stale_old (older, unprotected) is pruned.
    let shell = prune_releases_shell(
        releases.to_str().unwrap(),
        current.to_str().unwrap(),
        marker.to_str().unwrap(),
        1,
    );
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&shell)
        .status()
        .expect("run prune shell");
    assert!(status.success(), "prune shell exited non-zero");

    assert!(
        releases.join("cur_new").exists(),
        "current target must survive"
    );
    assert!(
        releases.join("prev_old").exists(),
        "previous-release target must survive even though it is the oldest"
    );
    assert!(
        releases.join("stale_new").exists(),
        "newest non-protected release is retained by keep=1"
    );
    assert!(
        !releases.join("stale_old").exists(),
        "old unprotected release must be pruned"
    );

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn detect_deploy_mode_picks_first_vs_redeploy() {
    let cfg = resolved();
    // No `current` symlink → first deploy.
    let first = RecordingExecutor::new().with_stdout("detect-current", "first");
    assert_eq!(
        probe_deploy_state(&cfg, &first).unwrap().mode,
        DeployMode::First
    );
    // `current` present and the marker says green → redeploy onto blue. The marker is
    // `{slot}\t{port}`; the port must not leak into the parsed slot.
    let redeploy = RecordingExecutor::new().with_stdout("detect-current", "redeploy:green\t3002");
    assert_eq!(
        probe_deploy_state(&cfg, &redeploy).unwrap().mode,
        DeployMode::Redeploy {
            live_slot: SLOT_GREEN,
        }
    );
    // An older slot-only marker (no port field) still parses.
    let legacy = RecordingExecutor::new().with_stdout("detect-current", "redeploy:green");
    assert_eq!(
        probe_deploy_state(&cfg, &legacy).unwrap().mode,
        DeployMode::Redeploy {
            live_slot: SLOT_GREEN,
        }
    );
    // A missing/blank marker on a redeploy defaults the live slot to blue.
    let default_blue = RecordingExecutor::new().with_stdout("detect-current", "redeploy:");
    assert_eq!(
        probe_deploy_state(&cfg, &default_blue).unwrap().mode,
        DeployMode::Redeploy {
            live_slot: SLOT_BLUE,
        }
    );
}

#[test]
fn probe_deploy_state_captures_the_proxy_list_section() {
    let cfg = resolved();
    // Real probe stdout: the redeploy mode line, the delimiter, then the list.
    let stdout = format!(
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n{}",
        proxy_list_serving("myapp", 3001)
    );
    let exec = RecordingExecutor::new().with_stdout("detect-current", stdout);
    let probe = probe_deploy_state(&cfg, &exec).unwrap();
    assert_eq!(
        probe.mode,
        DeployMode::Redeploy {
            live_slot: SLOT_BLUE,
        }
    );
    assert!(
        probe.proxy_list.contains("127.0.0.1:3001"),
        "proxy list section captured: {}",
        probe.proxy_list
    );
    // `kamal-proxy list` rides the same round-trip and never fails the probe.
    let shell = exec.shell_for("detect-current").expect("probe ran");
    assert!(
        shell.contains("kamal-proxy list") && shell.contains("|| true"),
        "probe runs kamal-proxy list best-effort: {shell}"
    );
    // Socket-pinned like `deploy_shell` (#1948): over SSH, pam_systemd's
    // `XDG_RUNTIME_DIR` points the CLI at a different socket than the supervised
    // service, so the list comes back empty and the drift reconcile goes blind.
    assert!(
        shell.contains("env -u XDG_RUNTIME_DIR kamal-proxy list"),
        "probe socket-pins the kamal-proxy list invocation: {shell}"
    );
    // No delimiter (older or scripted output) → empty list, mode unchanged.
    let legacy = RecordingExecutor::new().with_stdout("detect-current", "redeploy:green\t3002");
    let probe = probe_deploy_state(&cfg, &legacy).unwrap();
    assert_eq!(
        probe.mode,
        DeployMode::Redeploy {
            live_slot: SLOT_GREEN,
        }
    );
    assert!(
        probe.proxy_list.is_empty(),
        "no delimiter → empty proxy list"
    );
    assert_eq!(
        probe.installed_proxy_port,
        InstalledProxyPort::Absent,
        "a missing unit delimiter degrades to Absent (no spurious refuse)"
    );
}

#[test]
fn probe_deploy_state_captures_the_installed_proxy_port() {
    let cfg = resolved();
    // Realistic full probe stdout: mode, the list section, then the unit section
    // carrying the installed unit's `run --http-port 80` grep result.
    let stdout = format!(
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n{}\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80",
        proxy_list_serving("myapp", 3001)
    );
    let exec = RecordingExecutor::new().with_stdout("detect-current", stdout);
    let probe = probe_deploy_state(&cfg, &exec).unwrap();
    assert_eq!(
        probe.installed_proxy_port,
        InstalledProxyPort::Port(80),
        "the installed unit's --http-port is captured"
    );
    assert!(
        probe.proxy_list.contains("127.0.0.1:3001") && !probe.proxy_list.contains("--http-port"),
        "the list section is split off from the unit section: {}",
        probe.proxy_list
    );
    let shell = exec.shell_for("detect-current").expect("probe ran");
    assert!(
        shell.contains("--http-port")
            && shell.contains("/etc/systemd/system/kamal-proxy.service")
            && shell.contains("[ -f "),
        "probe greps the installed unit's --http-port guarded on the file: {shell}"
    );

    // Unit file absent → the probe prints the no-unit sentinel → Absent.
    let absent = RecordingExecutor::new().with_stdout(
        "detect-current",
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n---autumn-no-proxy-unit---",
    );
    assert_eq!(
        probe_deploy_state(&cfg, &absent)
            .unwrap()
            .installed_proxy_port,
        InstalledProxyPort::Absent,
        "the no-unit sentinel parses to Absent"
    );

    // Unit present but no parseable --http-port → Unreadable (fail closed).
    let unreadable = RecordingExecutor::new().with_stdout(
        "detect-current",
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n",
    );
    assert_eq!(
        probe_deploy_state(&cfg, &unreadable)
            .unwrap()
            .installed_proxy_port,
        InstalledProxyPort::Unreadable,
        "a present unit with no readable --http-port fails closed as Unreadable"
    );
}

#[test]
fn probe_release_dir_is_read_only_and_fails_closed() {
    // The release id has one-second granularity, so a fast retry reuses it. Uploading
    // into the dir `shared/previous-release` still names would make a later rollback
    // silently roll forward, so the deploy probes for the collision first.
    let cfg = resolved();

    let absent = RecordingExecutor::new().with_stdout("probe-release-dir", "absent");
    assert_eq!(
        probe_release_dir(&cfg, RELEASE_ID, &absent).unwrap(),
        ReleaseDirState::Absent,
        "a free release dir is the normal case"
    );

    let shell = absent.shell_for("probe-release-dir").expect("probe ran");
    assert_eq!(
        shell,
        format!(
            "if [ -d '{RELEASE_DIR}' ]; then printf '%s' 'present'; \
                     else printf '%s' 'absent'; fi"
        ),
        "the collision probe must be a read-only directory test",
    );
    assert_eq!(
        absent.run_labels(),
        vec!["probe-release-dir"],
        "the probe runs exactly one command and mutates nothing"
    );

    let present = RecordingExecutor::new().with_stdout("probe-release-dir", "present\n");
    assert_eq!(
        probe_release_dir(&cfg, RELEASE_ID, &present).unwrap(),
        ReleaseDirState::Present,
        "an existing release dir is reported"
    );

    // Output with neither sentinel cannot prove the dir is free, and the failure is
    // destructive: fail closed.
    let garbled = RecordingExecutor::new().with_stdout("probe-release-dir", "bash: -c: line 0");
    assert_eq!(
        probe_release_dir(&cfg, RELEASE_ID, &garbled).unwrap(),
        ReleaseDirState::Unreadable,
        "an unexpected capture must fail closed, never degrade to Absent"
    );
    let empty = RecordingExecutor::new();
    assert_eq!(
        probe_release_dir(&cfg, RELEASE_ID, &empty).unwrap(),
        ReleaseDirState::Unreadable,
        "empty output must fail closed (the trap every other probe degrades on)"
    );
}

#[test]
fn probe_rollback_target_dir_is_read_only_and_distinctly_labelled() {
    // A fleet compensation checks the target release dir still exists before flipping a
    // host back: `prune` runs per host, so the marker can name a dir this host removed.
    // Rolling back to it starts a unit whose ExecStart points nowhere, which fails the
    // readiness gate past the boundary, with no teardown.
    let previous = "/srv/autumn/myapp/releases/20260101T000000Z";

    let present = RecordingExecutor::new().with_stdout("probe-rollback-target", "present");
    assert_eq!(
        probe_rollback_target_dir(previous, &present).unwrap(),
        ReleaseDirState::Present,
        "a retained rollback target is the normal case"
    );
    assert_eq!(
        present
            .shell_for("probe-rollback-target")
            .expect("probe ran"),
        format!(
            "if [ -d '{previous}' ]; then printf '%s' 'present'; \
                 else printf '%s' 'absent'; fi"
        ),
        "the target probe must be the same read-only directory test",
    );
    assert_eq!(
        present.run_labels(),
        vec!["probe-rollback-target"],
        "the probe runs exactly one command, under its OWN label so a tape can \
             tell it apart from the candidate-dir collision probe, and mutates nothing"
    );

    let absent = RecordingExecutor::new().with_stdout("probe-rollback-target", "absent\n");
    assert_eq!(
        probe_rollback_target_dir(previous, &absent).unwrap(),
        ReleaseDirState::Absent,
        "a pruned rollback target must be reported so the caller declines"
    );
    let garbled = RecordingExecutor::new().with_stdout("probe-rollback-target", "bash: -c: line 0");
    assert_eq!(
        probe_rollback_target_dir(previous, &garbled).unwrap(),
        ReleaseDirState::Unreadable,
        "an unexpected capture must fail closed, never degrade to Present"
    );
}

#[test]
fn retry_drain_old_retries_once_and_reads_the_old_unit_state() {
    // #2279: after a failed `drain-old`, retry the stop once, then read the old unit.
    // Only a known sentinel shows the state.
    let cfg = resolved();
    let stopped = RecordingExecutor::new().with_stdout("drain-old-retry", "stopped\n");
    assert_eq!(
        retry_drain_old(&cfg, SLOT_BLUE, &stopped).unwrap(),
        OldSlotState::Stopped,
    );
    let shell = stopped.shell_for("drain-old-retry").expect("retry ran");
    assert_eq!(
        shell,
        "unit='myapp-blue.service'; \
             systemctl disable --now \"$unit\" >/dev/null 2>&1; \
             state=\"$(systemctl show --property=LoadState \"$unit\" 2>/dev/null) \
             $(systemctl show --property=ActiveState \"$unit\" 2>/dev/null) \
             $(systemctl show --property=UnitFileState \"$unit\" 2>/dev/null)\"; \
             case \"$state\" in \
             'LoadState=loaded ActiveState=inactive UnitFileState=disabled'|\
             'LoadState=loaded ActiveState=failed UnitFileState=disabled') \
             printf '%s' 'stopped' ;; \
             *) printf '%s' 'not-stopped' ;; esac",
        "retry the same stop, then read each property on its own line. \
             `is-active` is false while the unit is `deactivating`. An enabled unit \
             starts again at boot. A unit that is not found proves nothing.",
    );
    assert_eq!(stopped.run_labels(), vec!["drain-old-retry"]);

    let not_stopped = RecordingExecutor::new().with_stdout("drain-old-retry", "not-stopped");
    assert_eq!(
        retry_drain_old(&cfg, SLOT_BLUE, &not_stopped).unwrap(),
        OldSlotState::NotStopped,
    );
    for garbled in ["", "bash: -c: line 0", "stopped extra"] {
        let exec = RecordingExecutor::new().with_stdout("drain-old-retry", garbled);
        assert_eq!(
            retry_drain_old(&cfg, SLOT_BLUE, &exec).unwrap(),
            OldSlotState::Unreadable,
            "output {garbled:?} proves nothing, so it must not read as stopped",
        );
    }
    assert!(
        test_support::PROBE_LABELS.contains(&"drain-old-retry"),
        "the caller parses its stdout, so a strict fake must require a script"
    );
}

#[test]
fn strict_recording_executor_refuses_to_fake_an_unscripted_probe() {
    // The fake returns empty stdout for unscripted labels, and every probe parser reads
    // empty as "absent / first deploy", so a test that forgot to script a probe would
    // pass on the first-deploy branch. Strict mode panics instead.
    let cfg = resolved();
    let strict = RecordingExecutor::new().strict();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = probe_deploy_state(&cfg, &strict);
    }));
    assert!(
        panicked.is_err(),
        "an unscripted probe must fail loudly under strict mode"
    );

    // A scripted probe is unaffected, and non-probe labels never need scripting.
    let scripted = RecordingExecutor::new()
        .strict()
        .with_stdout("detect-current", "first\n");
    assert_eq!(
        probe_deploy_state(&cfg, &scripted).unwrap().mode,
        DeployMode::First,
        "strict mode changes nothing for a scripted probe"
    );
    assert!(
        run_ops(
            &[DeployOp::Run(RemoteCommand::new("prune", "true"))],
            &RecordingExecutor::new().strict()
        )
        .is_ok(),
        "strict mode only guards labels whose stdout is parsed"
    );
}

#[test]
fn parse_installed_proxy_port_classifies_the_unit_section() {
    // Sentinel → Absent.
    assert_eq!(
        parse_installed_proxy_port("---autumn-no-proxy-unit---"),
        InstalledProxyPort::Absent
    );
    // A single `--http-port N` match → Port(N) (whitespace tolerant).
    assert_eq!(
        parse_installed_proxy_port("--http-port 80"),
        InstalledProxyPort::Port(80)
    );
    assert_eq!(
        parse_installed_proxy_port("  --http-port    3000  "),
        InstalledProxyPort::Port(3000)
    );
    // Empty (unit present, no match) → Unreadable (fail closed).
    assert_eq!(
        parse_installed_proxy_port("   "),
        InstalledProxyPort::Unreadable
    );
    // Ambiguous (two matches) → Unreadable (fail closed).
    assert_eq!(
        parse_installed_proxy_port("--http-port 80\n--http-port 8080"),
        InstalledProxyPort::Unreadable
    );
    // Non-u16 / overflow → Unreadable.
    assert_eq!(
        parse_installed_proxy_port("--http-port 99999"),
        InstalledProxyPort::Unreadable
    );
}
