//! Marker commits and on-demand rollback.

use super::*;

#[test]
#[allow(clippy::too_many_lines)]
fn deploy_rollback_produces_exact_ordered_sequence() {
    // The previous-release marker names release A on its own blue slot, so rollback flips back
    // to blue (loopback 3001).
    let cfg = resolved();
    // The marker carries dir + slot + the release's PERSISTED port (3-field).
    let exec = RecordingExecutor::new().with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tblue\t3001",
    );
    let target = resolve_rollback_target(&cfg, 3000, &exec).expect("previous release resolves");
    assert_eq!(target.slot, SLOT_BLUE);
    assert_eq!(target.port, 3001);
    assert_eq!(
        target.release_dir,
        "/srv/autumn/myapp/releases/20260713T090000Z"
    );

    let ops = rollback_ops(&cfg, &proxy(), &target);
    run_ops(&ops, &exec).expect("recording executor never fails");

    // resolve-previous precedes the rollback ops: re-render the target unit + daemon-reload,
    // restart the previous slot, flip, commit markers, re-probe, drain the former-live slot.
    // write-target-unit is a WriteFile, so it is not in `run_labels`; see
    // `rollback_rerenders_target_unit_before_restart`.
    assert_eq!(
        exec.run_labels(),
        vec![
            "resolve-previous",
            "daemon-reload",
            "restart-previous",
            "proxy-flip",
            "commit-markers",
            "readiness-gate",
            "drain-rolled-back-slot",
        ],
        "unexpected rollback sequence"
    );

    // #1938: one op commits the markers, as in cutover. It records the release rolled back from
    // (its dir + the former-live green slot) as the previous release, repoints `current` to the
    // target, then marks blue live, in that order, each via temp file + `mv`.
    let commit = exec
        .shell_for("commit-markers")
        .expect("commit-markers ran");
    // (1) previous-release: reads current + the live-slot marker, falls back to
    // the former-live (green) slot, and writes the {dir}\t{slot}\t{port} format.
    assert!(
        commit.contains("readlink '/srv/autumn/myapp/current'")
            && commit.contains("cut -f1")
            && commit.contains("cut -s -f2")
            && commit.contains("|| lslot='green'"),
        "commit-markers reads current + the live-slot marker for previous-release: {commit}"
    );
    assert!(
        commit.contains("printf '%s\\t%s\\t%s' \"$prev\" \"$lslot\" \"$lport\""),
        "commit-markers writes the {{dir}}\\t{{slot}}\\t{{port}} previous-release format: {commit}"
    );
    // (2) current is repointed to the target (previous) release dir.
    assert!(
        commit.contains("ln -sfn")
            && commit.contains("/srv/autumn/myapp/releases/20260713T090000Z")
            && commit.contains("'/srv/autumn/myapp/current'"),
        "commit-markers repoints current to the target release: {commit}"
    );
    // (3) live-slot: the target (blue) becomes live on loopback port 3001, in
    // the exact {slot}\t{port} format.
    assert!(
        commit.contains("printf '%s\\t%s' 'blue' 3001"),
        "commit-markers writes the {{slot}}\\t{{port}} live-slot format: {commit}"
    );
    // Atomic writes: each marker via temp-file + `mv -f`, never a bare `>`
    // truncation onto a live marker.
    assert!(
        commit.contains("$(mktemp '/srv/autumn/myapp/shared/previous-release.tmp.XXXXXX')")
            && commit.contains("mv -f \"$ptmp\" '/srv/autumn/myapp/shared/previous-release'")
            && commit.contains("$(mktemp '/srv/autumn/myapp/shared/live-slot.tmp.XXXXXX')")
            && commit.contains("mv -f \"$ltmp\" '/srv/autumn/myapp/shared/live-slot'"),
        "both markers are written via temp-file + mv (atomic): {commit}"
    );
    assert!(
        !commit.contains("> '/srv/autumn/myapp/shared/live-slot'")
            && !commit.contains("> '/srv/autumn/myapp/shared/previous-release'"),
        "no bare `>` truncation onto a live marker (temp+mv only): {commit}"
    );
    // Internal order (load-bearing): previous-release write < current repoint <
    // live-slot write.
    let prev_write = commit
        .find("mv -f \"$ptmp\"")
        .expect("previous-release mv present");
    let link = commit.find("ln -sfn").expect("ln -sfn present");
    let live_write = commit
        .find("mv -f \"$ltmp\"")
        .expect("live-slot mv present");
    assert!(
        prev_write < link && link < live_write,
        "commit-markers order must be previous-release write < ln -sfn < live-slot write: {commit}"
    );

    // The previous unit starts before the flip, which is health-gated and would time out
    // against a stopped upstream. `enable` + `restart`, never `enable --now`, so a previous
    // slot left active with a stale process relaunches. The unit is re-rendered first; see
    // `rollback_rerenders_target_unit_before_restart`.
    let restart = exec.shell_for("restart-previous").expect("restart ran");
    assert!(
        restart.contains("systemctl enable 'myapp-blue.service'")
            && restart.contains("systemctl restart 'myapp-blue.service'"),
        "rollback force-relaunches the previous (blue) slot unit: {restart}"
    );
    assert!(
        !restart.contains("enable --now"),
        "rollback restart must not use `enable --now`: {restart}"
    );
    // The flip targets the PREVIOUS release's loopback address (blue = 3001).
    let flip = exec.shell_for("proxy-flip").expect("flip ran");
    assert!(
        flip.contains("kamal-proxy deploy") && flip.contains("--target '127.0.0.1:3001'"),
        "flip targets the previous release's address: {flip}"
    );
    // The re-probe targets the previous release's port.
    let gate = exec.shell_for("readiness-gate").expect("gate ran");
    assert!(gate.contains("127.0.0.1:3001/ready"), "gate: {gate}");

    // Ordering invariants.
    let labels = exec.run_labels();
    let pos = |l: &str| labels.iter().position(|&x| x == l).unwrap();
    assert!(
        pos("restart-previous") < pos("proxy-flip"),
        "the previous unit is up before the flip"
    );
    assert!(
        pos("proxy-flip") < pos("commit-markers"),
        "flip before committing the state markers"
    );
    assert!(
        pos("commit-markers") < pos("readiness-gate"),
        "commit the markers before the re-probe"
    );
    // The slot the rollback flipped traffic AWAY from (green, the former-live
    // slot) is drained AFTER the re-probe confirms the rolled-back release is
    // healthy — never the slot we rolled back to (blue).
    let drain = exec.shell_for("drain-rolled-back-slot").expect("drain ran");
    assert!(
        drain.contains("disable --now 'myapp-green.service'"),
        "rollback drains the former-live (green) slot: {drain}"
    );
    assert!(
        !drain.contains("myapp-blue.service"),
        "rollback must NOT drain the slot it rolled back to (blue): {drain}"
    );
    assert!(
        pos("readiness-gate") < pos("drain-rolled-back-slot"),
        "drain the former-live slot only after confirming the rollback is healthy"
    );
}

#[test]
fn commit_markers_writes_both_markers_atomically_via_temp_and_mv() {
    // #1938: each marker is written via a unique temp file + `mv` (an atomic rename), never a
    // truncating `>` onto the live marker, so a crash never leaves a half-written marker. The
    // wire formats the readers parse are kept: `{slot}\t{port}` for live-slot,
    // `{dir}\t{slot}\t{port}` for previous-release.
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");
    let commit = exec
        .shell_for("commit-markers")
        .expect("commit-markers ran");

    // live-slot: temp file in the marker's own shared/ dir, populated, then
    // atomically renamed onto the live marker. The `>` redirect targets ONLY the
    // temp file, and the exact `{slot}\t{port}` format is preserved.
    assert!(
        commit.contains("ltmp=$(mktemp '/srv/autumn/myapp/shared/live-slot.tmp.XXXXXX')"),
        "live-slot temp is mktemp'd in the shared dir (same-fs atomic mv): {commit}"
    );
    assert!(
        commit.contains("printf '%s\\t%s' 'green' 3002 > \"$ltmp\""),
        "live-slot payload ({{slot}}\\t{{port}}) is written to the temp file: {commit}"
    );
    assert!(
        commit.contains("mv -f \"$ltmp\" '/srv/autumn/myapp/shared/live-slot'"),
        "live-slot is committed by an atomic mv of the temp file: {commit}"
    );

    // previous-release: same temp+mv shape, guarded so it only writes when a
    // previous release exists, preserving the `{dir}\t{slot}\t{port}` format.
    assert!(
        commit.contains("ptmp=$(mktemp '/srv/autumn/myapp/shared/previous-release.tmp.XXXXXX')"),
        "previous-release temp is mktemp'd in the shared dir: {commit}"
    );
    assert!(
        commit.contains("printf '%s\\t%s\\t%s' \"$prev\" \"$lslot\" \"$lport\" > \"$ptmp\""),
        "previous-release payload ({{dir}}\\t{{slot}}\\t{{port}}) is written to the temp file: {commit}"
    );
    assert!(
        commit.contains("mv -f \"$ptmp\" '/srv/autumn/myapp/shared/previous-release'"),
        "previous-release is committed by an atomic mv of the temp file: {commit}"
    );
    // The "only write previous-release when a prev exists" guard is preserved.
    assert!(
        commit.contains("if [ -n \"$prev\" ]; then"),
        "previous-release write stays guarded on a non-empty prev: {commit}"
    );

    // Neither LIVE marker is ever the target of a bare truncating redirect.
    assert!(
        !commit.contains("> '/srv/autumn/myapp/shared/live-slot'")
            && !commit.contains("> '/srv/autumn/myapp/shared/previous-release'"),
        "markers are updated only via temp+mv, never a bare `>` truncation: {commit}"
    );
}

#[test]
fn rollback_rerenders_target_unit_before_restart() {
    // A redeploy that reuses a slot and fails before the flip leaves the slot unit pointing at
    // its removed candidate dir. Rollback must re-render the target unit from the marker (its
    // own dir + port) and daemon-reload before restarting.
    let cfg = resolved();
    // Target = the previous release (blue slot, persisted port 3001, its OWN
    // release dir), distinct from any current live release/config.
    let target = RollbackTarget {
        release_dir: "/srv/autumn/myapp/releases/20260713T090000Z".to_owned(),
        slot: SLOT_BLUE,
        port: 3001,
    };
    let ops = rollback_ops(&cfg, &proxy(), &target);

    // Locate the write-target-unit WriteFile and inspect its rendered contents.
    let (unit_idx, unit_path, unit_contents) = ops
        .iter()
        .enumerate()
        .find_map(|(i, op)| match op {
            DeployOp::WriteFile {
                label: "write-target-unit",
                remote_path,
                contents,
                ..
            } => Some((i, remote_path.clone(), contents.as_str().to_owned())),
            _ => None,
        })
        .expect("rollback re-renders the target unit");

    // Written to the TARGET slot's unit path (blue), not the former-live slot.
    assert_eq!(
        unit_path, "/etc/systemd/system/myapp-blue.service",
        "the re-rendered unit is written to the target slot's unit path"
    );
    // The unit points at the TARGET release's dir and persisted port — NOT a
    // current live dir/port — so rollback restores the correct ExecStart.
    assert!(
        unit_contents.contains("ExecStart=/srv/autumn/myapp/releases/20260713T090000Z/myapp"),
        "re-rendered unit ExecStart references the target release dir: {unit_contents}"
    );
    assert!(
        unit_contents.contains("WorkingDirectory=/srv/autumn/myapp/releases/20260713T090000Z"),
        "re-rendered unit WorkingDirectory is the target release dir: {unit_contents}"
    );
    assert!(
        unit_contents.contains("AUTUMN_SERVER__PORT=3001"),
        "re-rendered unit binds the target's persisted port (3001): {unit_contents}"
    );

    // Ordering: write-target-unit → daemon-reload → restart-previous.
    let label_idx = |want: &str| {
        ops.iter()
            .position(|op| op.label() == want)
            .unwrap_or_else(|| panic!("op {want} present"))
    };
    let reload_idx = label_idx("daemon-reload");
    let restart_idx = label_idx("restart-previous");
    assert!(
        unit_idx < reload_idx && reload_idx < restart_idx,
        "order must be write-target-unit ({unit_idx}) < daemon-reload ({reload_idx}) \
             < restart-previous ({restart_idx})"
    );
}

#[test]
fn rollback_reads_target_release_own_manifest_and_uploads_none() {
    // #1952: rollback renders the target unit from `target.release_dir`, so AUTUMN_MANIFEST_DIR
    // points at that release and the app loads its own manifest. Rollback uploads none; the
    // retained release dir still has the manifest shipped with that binary.
    let cfg = resolved();
    let target = RollbackTarget {
        release_dir: "/srv/autumn/myapp/releases/20260713T090000Z".to_owned(),
        slot: SLOT_BLUE,
        port: 3001,
    };
    let ops = rollback_ops(&cfg, &proxy(), &target);

    let unit_contents = ops
        .iter()
        .find_map(|op| match op {
            DeployOp::WriteFile {
                label: "write-target-unit",
                contents,
                ..
            } => Some(contents.as_str().to_owned()),
            _ => None,
        })
        .expect("rollback re-renders the target unit");
    assert!(
        unit_contents.contains(
            "Environment=AUTUMN_MANIFEST_DIR=/srv/autumn/myapp/releases/20260713T090000Z"
        ),
        "rolled-back unit points AUTUMN_MANIFEST_DIR at the target release dir \
             (its own manifest): {unit_contents}"
    );

    assert!(
        !ops.iter().any(|op| op.label() == "upload-config"),
        "rollback uploads no manifest — the target release dir already carries \
             the manifest it shipped with"
    );
}

#[test]
fn rollback_drains_the_slot_it_flipped_away_from() {
    // Rolling back must disable the slot traffic moved away from, so only the live slot
    // runs and two slots never run at once.
    let cfg = resolved();
    // The marker names the previous release on green: roll back to green, drain blue.
    let exec = RecordingExecutor::new().with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tgreen\t3002",
    );
    let target = resolve_rollback_target(&cfg, 3000, &exec).expect("previous release resolves");
    assert_eq!(target.slot, SLOT_GREEN, "roll back to the non-live slot");

    let ops = rollback_ops(&cfg, &proxy(), &target);
    run_ops(&ops, &exec).expect("recording executor never fails");

    let labels = exec.run_labels();
    let pos = |l: &str| labels.iter().position(|&x| x == l).unwrap();

    let drain = exec.shell_for("drain-rolled-back-slot").expect("drain ran");
    assert!(
        drain.contains("disable --now 'myapp-blue.service'"),
        "drain targets other_slot(previous) = the former-live blue slot: {drain}"
    );
    assert!(
        !drain.contains("myapp-green.service"),
        "drain must NOT target the slot we rolled back to (green): {drain}"
    );
    assert!(
        pos("proxy-flip") < pos("drain-rolled-back-slot"),
        "drain the former-live slot only after the flip moves traffic off it"
    );
    assert!(
        pos("readiness-gate") < pos("drain-rolled-back-slot"),
        "drain only after the rolled-back release is confirmed healthy"
    );
}

/// Resolve a rollback target from a scripted `resolve-previous` probe (blue,
/// loopback 3001) and build its ops + teardown.
fn sample_rollback(
    exec: &RecordingExecutor,
) -> (ResolvedDeployConfig, Vec<DeployOp>, Vec<DeployOp>) {
    let cfg = resolved();
    let target = resolve_rollback_target(&cfg, 3000, exec).expect("previous release resolves");
    let ops = rollback_ops(&cfg, &proxy(), &target);
    let teardown = rollback_teardown_ops(&cfg, &target);
    (cfg, ops, teardown)
}

#[test]
fn rollback_flip_failure_disables_restarted_slot_and_leaves_original() {
    // The health-gated flip fails (the previous release never passes /ready). Traffic
    // never moved, so execute_rollback disables the slot it restarted, keeps the target's
    // release dir, writes no marker and fails with RollbackFailed: the original release
    // still serves.
    let exec = RecordingExecutor::failing_on("proxy-flip").with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tblue\t3001",
    );
    let (_cfg, ops, teardown) = sample_rollback(&exec);
    let checks = vec![PreflightCheck::pass("ssh_reachability", "ok")];

    let err = execute_rollback(&checks, &ops, &teardown, &exec)
        .expect_err("a flip failure must fail the rollback");
    assert!(
        matches!(
            err,
            DeployExecError::RollbackFailed {
                failed_step: "proxy-flip",
                ..
            }
        ),
        "expected RollbackFailed at proxy-flip, got {err:?}"
    );

    let labels = exec.run_labels();
    assert!(
        labels.contains(&"teardown-rollback-slot"),
        "the restarted slot must be disabled: {labels:?}"
    );
    let td = exec
        .shell_for("teardown-rollback-slot")
        .expect("teardown-rollback-slot ran");
    assert!(
        td.contains("disable --now 'myapp-blue.service'"),
        "teardown disables the slot the rollback restarted: {td}"
    );
    // The target's release dir is a retained release, not a half-written candidate:
    // no `rm -rf` anywhere in the sequence.
    assert!(
        !exec.calls().iter().any(|c| matches!(
            c,
            RecordedCall::Run { shell, .. } if shell.contains("rm -rf")
        )),
        "the target release dir must NOT be removed: {:?}",
        exec.calls()
    );
    // `commit-markers` runs after the flip, so a failure at the flip writes no marker.
    assert!(
        !labels.contains(&"commit-markers"),
        "no marker may be written on a pre-/at-flip failure: {labels:?}"
    );
    assert!(
        !labels.contains(&"readiness-gate") && !labels.contains(&"drain-rolled-back-slot"),
        "no post-flip op may run after a failed flip: {labels:?}"
    );
}

#[test]
fn rollback_restart_previous_failure_disables_restarted_slot() {
    // A failure before the flip (`restart-previous`) gets the same cleanup: the restarted
    // slot is disabled, no flip is attempted and no marker is written.
    let exec = RecordingExecutor::failing_on("restart-previous").with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tblue\t3001",
    );
    let (_cfg, ops, teardown) = sample_rollback(&exec);
    let checks = vec![PreflightCheck::pass("ssh_reachability", "ok")];

    let err = execute_rollback(&checks, &ops, &teardown, &exec)
        .expect_err("a restart-previous failure must fail the rollback");
    assert!(
        matches!(
            err,
            DeployExecError::RollbackFailed {
                failed_step: "restart-previous",
                ..
            }
        ),
        "expected RollbackFailed at restart-previous, got {err:?}"
    );

    let labels = exec.run_labels();
    let td = exec
        .shell_for("teardown-rollback-slot")
        .expect("teardown-rollback-slot ran");
    assert!(
        td.contains("disable --now 'myapp-blue.service'"),
        "teardown disables the slot the rollback restarted: {td}"
    );
    assert!(
        !labels.contains(&"proxy-flip"),
        "no flip after a restart-previous failure: {labels:?}"
    );
    assert!(
        !labels.contains(&"commit-markers"),
        "no marker may be written: {labels:?}"
    );
    assert!(
        !exec.calls().iter().any(|c| matches!(
            c,
            RecordedCall::Run { shell, .. } if shell.contains("rm -rf")
        )),
        "the target release dir must NOT be removed: {:?}",
        exec.calls()
    );
}

#[test]
fn execute_rollback_happy_path_runs_full_sequence_without_teardown() {
    let exec = RecordingExecutor::new().with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tblue\t3001",
    );
    let (_cfg, ops, teardown) = sample_rollback(&exec);
    let checks = vec![PreflightCheck::pass("ssh_reachability", "ok")];

    execute_rollback(&checks, &ops, &teardown, &exec).expect("a healthy rollback succeeds");
    let labels = exec.run_labels();
    assert_eq!(
        labels,
        vec![
            "resolve-previous",
            "daemon-reload",
            "restart-previous",
            "proxy-flip",
            "commit-markers",
            "readiness-gate",
            "drain-rolled-back-slot",
        ],
        "happy-path rollback runs the full sequence"
    );
    assert!(
        !labels.contains(&"teardown-rollback-slot"),
        "a healthy rollback must not disable the restarted slot: {labels:?}"
    );
}

#[test]
fn execute_rollback_preflight_failure_aborts_before_any_call() {
    let cfg = resolved();
    let exec = RecordingExecutor::new();
    let target = RollbackTarget {
        release_dir: "/srv/autumn/myapp/releases/20260713T090000Z".to_owned(),
        slot: SLOT_BLUE,
        port: 3001,
    };
    let ops = rollback_ops(&cfg, &proxy(), &target);
    let teardown = rollback_teardown_ops(&cfg, &target);
    let checks = vec![
        PreflightCheck::pass("signing_secret", "ok"),
        PreflightCheck::fail("ssh_reachability", "no target host configured", "set host"),
    ];
    let err = execute_rollback(&checks, &ops, &teardown, &exec)
        .expect_err("failing preflight must abort the rollback");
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
