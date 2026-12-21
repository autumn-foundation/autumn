//! Redeploy cutover and candidate teardown.

use super::*;

#[test]
#[allow(clippy::too_many_lines)]
fn redeploy_produces_exact_zero_downtime_sequence() {
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=topsecret\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");

    // The full ordered run sequence. The cutover leads with the proxy-unit refresh (#2070):
    // snapshot, idempotent install, change-gated restart and re-register. `proxy-write-unit` is
    // a WriteFile, so it is uploaded rather than in `run_labels`; uploads are asserted
    // separately.
    assert_eq!(
        exec.run_labels(),
        vec![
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
        ],
        "unexpected cutover sequence"
    );

    // The candidate's env (0600) and unit are written on a SEPARATE loopback
    // port before it starts.
    assert!(
        exec.calls().iter().any(|c| matches!(
            c,
            RecordedCall::Upload { remote_path, mode }
                if remote_path == "/srv/autumn/myapp/shared/autumn.env" && *mode == Some(0o600)
        )),
        "candidate env written 0600"
    );
    assert!(
        exec.calls().iter().any(|c| matches!(
            c,
            RecordedCall::Upload { remote_path, .. }
                if remote_path == "/etc/systemd/system/myapp-green.service"
        )),
        "candidate unit is the idle (green) slot"
    );
    // The candidate binds green = public+2 = 3002 and the flip targets it.
    let gate = exec.shell_for("readiness-gate").expect("gate ran");
    assert!(gate.contains("127.0.0.1:3002/ready"), "gate: {gate}");
    let flip = exec.shell_for("proxy-flip").expect("flip ran");
    assert!(
        flip.contains("kamal-proxy deploy") && flip.contains("--target '127.0.0.1:3002'"),
        "flip targets the candidate: {flip}"
    );
    // The old (blue) release is drained.
    let drain = exec.shell_for("drain-old").expect("drain ran");
    assert!(
        drain.contains("disable --now 'myapp-blue.service'"),
        "{drain}"
    );

    // #1938: one op commits the three post-flip markers. It reads the pre-repoint `current` and
    // the live (blue) slot marker, records them as the previous release, repoints `current`,
    // then marks green live, in that order, each via temp file + `mv`.
    let commit = exec
        .shell_for("commit-markers")
        .expect("commit-markers ran");
    // (1) previous-release: reads current + the live-slot marker (slot AND port,
    // so it persists the replaced release's REAL listener port), falls back to
    // the live (blue) slot, and writes {dir}\t{slot}\t{port}.
    assert!(
        commit.contains("readlink '/srv/autumn/myapp/current'")
            && commit.contains("cut -f1")
            && commit.contains("cut -s -f2")
            && commit.contains("|| lslot='blue'"),
        "commit-markers reads current + the live-slot marker for previous-release: {commit}"
    );
    assert!(
        commit.contains("printf '%s\\t%s\\t%s' \"$prev\" \"$lslot\" \"$lport\""),
        "commit-markers writes the {{dir}}\\t{{slot}}\\t{{port}} previous-release format: {commit}"
    );
    // (2) current is repointed to the new release dir.
    assert!(
        commit.contains("ln -sfn")
            && commit.contains(RELEASE_DIR)
            && commit.contains("'/srv/autumn/myapp/current'"),
        "commit-markers repoints current to the new release: {commit}"
    );
    // (3) live-slot: the candidate (green) becomes live on loopback port 3002,
    // in the exact {slot}\t{port} format.
    assert!(
        commit.contains("printf '%s\\t%s' 'green' 3002"),
        "commit-markers writes the {{slot}}\\t{{port}} live-slot format: {commit}"
    );
    // Atomic writes: each marker is updated via a unique temp file + `mv -f`,
    // and neither live marker is ever the target of a bare `>` truncation.
    assert!(
        commit.contains("$(mktemp '/srv/autumn/myapp/shared/previous-release.tmp.XXXXXX')")
            && commit.contains("mv -f \"$ptmp\" '/srv/autumn/myapp/shared/previous-release'"),
        "previous-release is written via temp-file + mv (atomic): {commit}"
    );
    assert!(
        commit.contains("$(mktemp '/srv/autumn/myapp/shared/live-slot.tmp.XXXXXX')")
            && commit.contains("mv -f \"$ltmp\" '/srv/autumn/myapp/shared/live-slot'"),
        "live-slot is written via temp-file + mv (atomic): {commit}"
    );
    assert!(
        !commit.contains("> '/srv/autumn/myapp/shared/live-slot'")
            && !commit.contains("> '/srv/autumn/myapp/shared/previous-release'"),
        "no bare `>` truncation onto a live marker (temp+mv only): {commit}"
    );
    // Internal order (load-bearing): previous-release write < current repoint <
    // live-slot write — the previous-release marker must be captured from the
    // pre-repoint state before `current`/live-slot change.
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

    // Ordering invariants: migrate BEFORE the flip; the flip ONLY after a
    // passing readiness gate.
    let labels = exec.run_labels();
    let pos = |l: &str| labels.iter().position(|&x| x == l).unwrap();
    // The candidate start uses `enable` + `restart`, never `enable --now`, so an idle slot left
    // active by drift relaunches instead of letting the readiness gate probe a stale process.
    let start_candidate = exec
        .shell_for("start-candidate")
        .expect("start-candidate ran");
    assert!(
        start_candidate.contains("systemctl enable 'myapp-green.service'")
            && start_candidate.contains("systemctl restart 'myapp-green.service'"),
        "candidate start must force a restart, not `enable --now`: {start_candidate}"
    );
    assert!(
        !start_candidate.contains("enable --now"),
        "candidate start must not use `enable --now`: {start_candidate}"
    );
    assert!(
        pos("daemon-reload") < pos("start-candidate"),
        "daemon-reload must precede the candidate start so restart loads the new unit"
    );
    assert!(pos("migrate") < pos("proxy-flip"), "migrate before flip");
    assert!(
        pos("readiness-gate") < pos("proxy-flip"),
        "flip only after a passing readiness gate"
    );
    assert!(
        pos("proxy-flip") < pos("commit-markers"),
        "flip before committing the state markers"
    );
    assert!(
        pos("commit-markers") < pos("drain-old"),
        "commit the markers before draining the old release"
    );
    assert!(pos("drain-old") < pos("prune"), "drain before prune");
}

#[test]
fn cutover_ops_skip_omits_only_the_migrate_op() {
    // #1621: hosts 2..N of a fleet build their cutover with `MigrateStep::Skip`. Skip must
    // remove `migrate` and nothing else, or the boundary lookup in `execute_with_teardown`, and
    // the per-host auto-rollback built on it, would change meaning. Deriving `Skip`'s vector
    // from `Run`'s keeps this in step with `redeploy_produces_exact_zero_downtime_sequence`.
    let labels = |ops: &[DeployOp]| ops.iter().map(DeployOp::label).collect::<Vec<_>>();
    let run = labels(&sample_cutover_ops_with(
        Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"),
        MigrateStep::Run,
    ));
    let skip = labels(&sample_cutover_ops_with(
        Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"),
        MigrateStep::Skip,
    ));

    assert_eq!(
        run.iter().filter(|l| **l == "migrate").count(),
        1,
        "MigrateStep::Run must emit exactly one migrate op, got: {run:?}"
    );
    let expected: Vec<&'static str> = run.iter().copied().filter(|l| *l != "migrate").collect();
    assert_eq!(
        skip, expected,
        "MigrateStep::Skip must be MigrateStep::Run minus exactly the `migrate` \
             op\n  run:  {run:?}\n  skip: {skip:?}"
    );
    assert!(
        !skip.contains(&"migrate"),
        "a skipped cutover must carry no migrate op, got: {skip:?}"
    );
    assert!(
        skip.contains(&"proxy-flip"),
        "skipping the migration must not disturb the cutover boundary, got: {skip:?}"
    );
}

#[test]
fn cutover_refreshes_proxy_unit_and_restarts_only_when_changed() {
    // #2070: the redeploy path refreshes the shared proxy unit so a changed unit reaches
    // existing hosts. It restarts the proxy only when the unit changed and re-registers the
    // live upstream right away, so :80 is routeless only for about the restart.
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));

    // (a) The unit is rewritten to its final path, as on the first deploy; this delivers it to
    // an already-provisioned host.
    assert!(
            ops.iter().any(|op| matches!(
                op,
                DeployOp::WriteFile { label: "proxy-write-unit", remote_path, contents: FileContents::Plain(unit), .. }
                    if remote_path == "/etc/systemd/system/kamal-proxy.service"
                        && unit.contains("StateDirectory=kamal-proxy\n")
                        && unit.contains("Environment=HOME=/var/lib/kamal-proxy\n")
            )),
            "cutover must rewrite the reboot-durable proxy unit to its final path"
        );

    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");
    let labels = exec.run_labels();
    let pos = |l: &str| labels.iter().position(|&x| x == l);

    // (b) The proxy refresh LEADS the cutover (before the candidate is prepared)
    // and, crucially, the change-gated restart+re-register runs BEFORE the flip —
    // so on a changed unit the live route is restored up front, keeping :80 served
    // through the whole candidate-start/migrate/readiness window.
    assert!(
        pos("proxy-install").is_some(),
        "cutover installs the proxy unit"
    );
    let restart = pos("proxy-restart-if-changed").expect("restart-if-changed present");
    assert!(
        pos("proxy-snapshot-unit").unwrap() < pos("proxy-install").unwrap()
            && pos("proxy-install").unwrap() < restart,
        "snapshot → install → restart-if-changed, in order: {labels:?}"
    );
    assert!(
        restart < pos("prepare-dirs").unwrap() && restart < pos("proxy-flip").unwrap(),
        "the proxy refresh precedes the candidate work and the flip: {labels:?}"
    );

    // (c) The snapshot captures the CURRENT unit's content hash before the write.
    let snapshot = exec.shell_for("proxy-snapshot-unit").expect("snapshot ran");
    assert!(
        snapshot.contains("sha256sum '/etc/systemd/system/kamal-proxy.service'")
            && snapshot.contains("/tmp/autumn-kamal-proxy-unit-20260714T120000Z.sha256"),
        "snapshot hashes the live unit into a per-release scratch path: {snapshot}"
    );

    // (d) The restart is CHANGE-GATED (unchanged unit → no restart), only fires
    // while the proxy is active, and — only then — re-registers the CURRENT live
    // upstream (blue = 127.0.0.1:3001), socket-pinned like every other CLI call.
    let restart_sh = exec
        .shell_for("proxy-restart-if-changed")
        .expect("restart-if-changed ran");
    assert!(
        restart_sh.contains("if [ \"$new\" = \"$old\" ]; then exit 0; fi"),
        "an UNCHANGED unit must short-circuit before any restart: {restart_sh}"
    );
    assert!(
        restart_sh.contains("systemctl is-active --quiet kamal-proxy.service")
            && restart_sh.contains("systemctl restart kamal-proxy.service"),
        "on a change it restarts the live proxy: {restart_sh}"
    );
    assert!(
        restart_sh.contains(
            "env -u XDG_RUNTIME_DIR kamal-proxy deploy 'myapp' --target '127.0.0.1:3001'"
        ),
        "on a change it re-registers the CURRENT live upstream, socket-pinned: {restart_sh}"
    );
    // The re-register sits AFTER the restart within the one command (so no SSH
    // round-trip interposes), and the whole restart block is downstream of the
    // change gate.
    let gate = restart_sh
        .find("if [ \"$new\" = \"$old\" ]")
        .expect("change gate present");
    let do_restart = restart_sh
        .find("systemctl restart kamal-proxy.service")
        .expect("restart present");
    let reregister = restart_sh
        .find("kamal-proxy deploy 'myapp' --target '127.0.0.1:3001'")
        .expect("re-register present");
    assert!(
        gate < do_restart && do_restart < reregister,
        "order must be change-gate → restart → re-register: {restart_sh}"
    );
}

#[test]
fn redeploy_migration_failure_leaves_old_serving_and_cleans_candidate() {
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let teardown = sample_teardown_ops();
    // The migrate one-shot fails (as a bad migration would on the host).
    let exec = RecordingExecutor::failing_on("migrate");
    let checks = vec![PreflightCheck::pass("ssh_reachability", "ok")];
    let err = execute_redeploy(&checks, &ops, &teardown, &exec)
        .expect_err("a failed migration must fail the deploy");
    // The error names migrate as the failed step and reports the candidate was
    // rolled back with the previous release still serving.
    assert!(
        matches!(
            err,
            DeployExecError::CandidateRolledBack {
                failed_step: "migrate",
                ..
            }
        ),
        "expected a CandidateRolledBack at migrate, got {err:?}"
    );

    let labels = exec.run_labels();
    // No flip, drain or promote: the old release is untouched and still serving.
    assert!(
        !labels.contains(&"proxy-flip"),
        "no flip after a failed migration"
    );
    assert!(!labels.contains(&"drain-old"), "old release not drained");
    assert!(
        !labels.contains(&"commit-markers"),
        "current not repointed (commit-markers never ran)"
    );
    assert!(!labels.contains(&"prune"), "nothing pruned");
    // The candidate is explicitly torn down: its slot unit is stopped/disabled
    // and its release dir removed so a retry starts clean.
    assert!(
        labels.contains(&"teardown-candidate-unit") && labels.contains(&"teardown-candidate-dir"),
        "candidate must be torn down: {labels:?}"
    );
    let td_unit = exec
        .shell_for("teardown-candidate-unit")
        .expect("teardown-candidate-unit ran");
    assert!(
        td_unit.contains("disable --now 'myapp-green.service'"),
        "teardown stops+disables the candidate (green) slot unit: {td_unit}"
    );
    let td_dir = exec
        .shell_for("teardown-candidate-dir")
        .expect("teardown-candidate-dir ran");
    assert!(
        td_dir.contains("rm -rf") && td_dir.contains(RELEASE_DIR),
        "teardown removes the candidate release dir: {td_dir}"
    );
}

#[test]
fn redeploy_readiness_failure_auto_rolls_back_and_tears_down_candidate() {
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let teardown = sample_teardown_ops();
    // The candidate never reports /ready within the window.
    let exec = RecordingExecutor::failing_on("readiness-gate");
    let checks = vec![PreflightCheck::pass("ssh_reachability", "ok")];
    let err = execute_redeploy(&checks, &ops, &teardown, &exec)
        .expect_err("a readiness timeout must fail the deploy");
    assert!(
        matches!(
            err,
            DeployExecError::CandidateRolledBack {
                failed_step: "readiness-gate",
                ..
            }
        ),
        "expected a CandidateRolledBack at readiness-gate, got {err:?}"
    );

    let labels = exec.run_labels();
    // Traffic never flips to an unhealthy candidate, and the old release keeps serving.
    assert!(
        !labels.contains(&"proxy-flip"),
        "no flip on readiness timeout"
    );
    assert!(!labels.contains(&"drain-old"), "old release not drained");
    assert!(
        !labels.contains(&"commit-markers"),
        "current not repointed (commit-markers never ran)"
    );
    // The failed candidate is torn down.
    assert!(
        labels.contains(&"teardown-candidate-unit") && labels.contains(&"teardown-candidate-dir"),
        "candidate must be torn down: {labels:?}"
    );
    let td_unit = exec
        .shell_for("teardown-candidate-unit")
        .expect("teardown-candidate-unit ran");
    assert!(
        td_unit.contains("disable --now 'myapp-green.service'"),
        "teardown stops+disables the candidate (green) slot unit: {td_unit}"
    );
    let td_dir = exec
        .shell_for("teardown-candidate-dir")
        .expect("teardown-candidate-dir ran");
    assert!(
        td_dir.contains(RELEASE_DIR),
        "teardown removes the candidate release dir: {td_dir}"
    );
}

#[test]
fn teardown_fails_safe_when_boundary_missing() {
    // If the go-live boundary op is missing or mislabeled the candidate may already be live, so
    // a late failure must surface the raw error and never run teardown.
    let ops = vec![
        DeployOp::Run(RemoteCommand::new("upload-release", "true")),
        // Mislabeled: the real boundary label is "proxy-flip", so the position
        // lookup resolves to `None` (boundary unknown).
        DeployOp::Run(RemoteCommand::new("prxy-flip-typo", "true")),
        // A late op, after where the flip would have moved traffic, fails.
        DeployOp::Run(RemoteCommand::new("commit-markers", "true")),
    ];
    let teardown = vec![
        DeployOp::Run(RemoteCommand::new("teardown-candidate-unit", "true")),
        DeployOp::Run(RemoteCommand::new("teardown-candidate-dir", "true")),
    ];
    let exec = RecordingExecutor::failing_on("commit-markers");
    let checks = vec![PreflightCheck::pass("ssh_reachability", "ok")];

    let err = execute_with_teardown(
        &checks,
        &ops,
        &teardown,
        "proxy-flip",
        TeardownKind::PreviousStillServing,
        &exec,
    )
    .expect_err("a late failure must still surface an error");

    // The raw executor error is surfaced verbatim — NOT wrapped as a rollback.
    assert!(
        matches!(
            err,
            DeployExecError::CommandFailed {
                label: "commit-markers",
                ..
            }
        ),
        "an unknown boundary must surface the raw error, not a teardown wrapper: {err:?}"
    );

    // No teardown ran: the possibly-live candidate is left untouched.
    let labels = exec.run_labels();
    assert!(
        !labels.iter().any(|l| l.starts_with("teardown")),
        "a missing/mislabeled boundary must never trigger teardown: {labels:?}"
    );
    assert!(
        !labels.contains(&"teardown-candidate-unit") && !labels.contains(&"teardown-candidate-dir"),
        "candidate must not be disabled or removed on an unknown boundary: {labels:?}"
    );
}
