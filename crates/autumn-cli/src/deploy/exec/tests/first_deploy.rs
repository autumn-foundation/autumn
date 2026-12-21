//! First deploys, unit quoting, remote paths and the migrate one-shot.

use super::*;

#[test]
fn detect_current_prints_no_proxy_sentinel_literally() {
    // The "no proxy unit" sentinel begins with `--`, so it must be printed as `printf '%s'
    // '<sentinel>'`. As the format string, POSIX printf parses `--` as an option and exits
    // non-zero on every host without a kamal-proxy unit.
    let cfg = resolved();
    let exec = RecordingExecutor::new();
    // Scripted-empty stdout; we only care about the emitted shell command.
    let _ = probe_deploy_state(&cfg, &exec);
    let shell = exec
        .shell_for("detect-current")
        .expect("detect-current ran");
    let safe = format!("printf '%s' '{NO_PROXY_UNIT_SENTINEL}'");
    let unsafe_form = format!("printf '{NO_PROXY_UNIT_SENTINEL}'");
    assert!(
        shell.contains(&safe),
        "the no-proxy sentinel must be printed via `printf '%s'`: {shell}"
    );
    assert!(
        !shell.contains(&unsafe_form),
        "the no-proxy sentinel must not be printed as a bare printf format \
             string (its `--` prefix would be parsed as an invalid option): {shell}"
    );
}

#[test]
fn first_deploy_installs_and_routes_proxy() {
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=topsecret\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");
    let labels = exec.run_labels();

    // The proxy is installed, then routed at the initial release once it is ready, so a later
    // redeploy has an upstream to flip away from.
    let install = labels
        .iter()
        .position(|&l| l == "proxy-install")
        .expect("proxy is installed on first deploy");
    let route = labels
        .iter()
        .position(|&l| l == "proxy-route")
        .expect("proxy is routed at the initial release");
    let readiness = labels
        .iter()
        .position(|&l| l == "readiness-gate")
        .expect("readiness gate");
    assert!(install < route, "proxy is installed before it is routed");
    assert!(
        readiness < route,
        "proxy is routed only after the app reports /ready"
    );

    // The proxy unit is written to the public port; the app unit is a
    // slot-scoped unit on a SEPARATE loopback port (never the public port).
    let proxy_unit = exec.shell_for("proxy-install").expect("proxy-install ran");
    assert_eq!(
        proxy_unit,
        "systemctl daemon-reload && systemctl enable --now kamal-proxy.service",
    );
    // The proxy unit is written straight to its final path with no `.new` staging file, so
    // concurrent shared-host deploys cannot race on one.
    assert!(
        exec.calls().iter().any(|c| matches!(
            c,
            RecordedCall::Upload { remote_path, .. }
                if remote_path == "/etc/systemd/system/kamal-proxy.service"
        )),
        "the proxy systemd unit is written to its final path"
    );
    let enable = exec.shell_for("enable-now").expect("enable-now ran");
    assert!(
        enable.contains("myapp-blue.service"),
        "the app runs as a slot-scoped unit: {enable}"
    );
    // The start relaunches the new unit with `enable` + `restart`, never `enable --now`, so a
    // slot left active by drift does not keep serving a stale process.
    assert!(
        enable.contains("systemctl enable 'myapp-blue.service'")
            && enable.contains("systemctl restart 'myapp-blue.service'"),
        "first-deploy start must force a restart, not `enable --now`: {enable}"
    );
    assert!(
        !enable.contains("enable --now"),
        "first-deploy start must not use `enable --now` (won't relaunch an active slot): {enable}"
    );
    // daemon-reload must precede the start so `restart` loads the new unit.
    let dr = labels.iter().position(|&l| l == "daemon-reload");
    let start = labels.iter().position(|&l| l == "enable-now");
    assert!(
        dr.is_some() && start.is_some() && dr < start,
        "daemon-reload must precede the app start so restart loads the new unit"
    );
    // Blue binds public+1 = 3001 (loopback), not the public 3000.
    let gate = exec.shell_for("readiness-gate").expect("gate ran");
    assert!(gate.contains("127.0.0.1:3001/ready"), "gate: {gate}");
    let route_cmd = exec.shell_for("proxy-route").expect("route ran");
    assert!(
        route_cmd.contains("--target '127.0.0.1:3001'"),
        "proxy routes at the blue loopback port: {route_cmd}"
    );
}

/// AC-3 (issue #1607) on the FIRST deploy: pending migrations must run before
/// the new version takes traffic. The first deploy used to skip migrations
/// entirely, so a database-backed app's very first `deploy up` health-gated and
/// routed an app whose schema had never been applied.
#[test]
fn first_deploy_runs_pending_migrations_before_the_app_starts() {
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=topsecret\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");
    let labels = exec.run_labels();
    let pos = |needle: &str| labels.iter().position(|&l| l == needle);

    let migrate = pos("migrate").expect("the first deploy runs pending migrations");
    // BEFORE the app starts (stricter than the redeploy path, which starts the
    // candidate first): a first deploy has no live release to protect, and an
    // app booted against an unmigrated schema can crash-loop under systemd
    // before the gate ever runs.
    assert!(
        migrate < pos("enable-now").expect("the app starts"),
        "migrations must run before the first release starts: {labels:?}"
    );
    // ... and therefore before it is health-gated and takes traffic.
    assert!(
        migrate < pos("readiness-gate").expect("readiness gate")
            && migrate < pos("proxy-route").expect("proxy is routed"),
        "migrations must precede the readiness gate and the route: {labels:?}"
    );
    // The env file the one-shot reads, and the binary it runs, must be uploaded
    // BEFORE it — an existence check alone would stay green if either upload
    // moved after the migration.
    let calls = exec.calls();
    let migrate_call = calls
        .iter()
        .position(|c| c.run_label() == Some("migrate"))
        .expect("migrate is recorded");
    for path in [
        "/srv/autumn/myapp/shared/autumn.env",
        "/srv/autumn/myapp/releases/20260714T120000Z/myapp",
    ] {
        let uploaded = calls
            .iter()
            .position(
                |c| matches!(c, RecordedCall::Upload { remote_path, .. } if remote_path == path),
            )
            .unwrap_or_else(|| panic!("{path} is uploaded"));
        assert!(
            uploaded < migrate_call,
            "{path} must be in place before the migrate one-shot runs: {calls:?}"
        );
    }
    // The same real, blocking one-shot the redeploy path uses: `--wait` is what
    // makes a failed migration stop `run_ops` before anything takes traffic.
    let shell = exec.shell_for("migrate").expect("migrate ran");
    assert!(
        shell.contains("systemd-run --wait")
            && shell.contains("--setenv=AUTUMN_MIGRATE=1")
            && shell.contains("/srv/autumn/myapp/releases/20260714T120000Z/myapp"),
        "the first deploy runs the real migrate one-shot from the release dir: {shell}"
    );
}

/// Every remote shell line that names a slot or migrate unit.
fn unit_naming_shells() -> Vec<(String, &'static str, String)> {
    let env = || Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n");
    let cfg = resolved();
    let first = SlotPlan::first(3000);
    let redeploy = SlotPlan::redeploy(3000, SLOT_BLUE);
    let target = RollbackTarget {
        release_dir: "/srv/autumn/myapp/releases/20260713T090000Z".to_owned(),
        slot: SLOT_BLUE,
        port: 3001,
    };
    let groups: [(&str, Vec<DeployOp>); 7] = [
        ("first deploy", sample_ops(env())),
        ("cutover", sample_cutover_ops(env())),
        ("rollback", rollback_ops(&cfg, &proxy(), &target)),
        ("rollback teardown", rollback_teardown_ops(&cfg, &target)),
        (
            "candidate teardown",
            candidate_teardown_ops(&cfg, RELEASE_ID, &redeploy),
        ),
        (
            "first-deploy teardown",
            first_deploy_teardown_ops(&cfg, RELEASE_ID, &first),
        ),
        (
            "sqlite first deploy",
            first_deploy_ops(
                &resolved_sqlite(),
                &proxy(),
                "",
                env(),
                Path::new("/local/target/release/myapp"),
                &[],
                RELEASE_ID,
                &first,
                MigrateStep::Run,
            ),
        ),
    ];
    groups
        .into_iter()
        .flat_map(|(group, ops)| {
            ops.into_iter().filter_map(move |op| match op {
                DeployOp::Run(cmd) if cmd.shell.contains("myapp-") => {
                    Some((group.to_owned(), cmd.label, cmd.shell))
                }
                _ => None,
            })
        })
        .collect()
}

/// A unit operand is one shell word, also if a name slips past `resolve`.
#[test]
fn every_unit_operand_is_shell_quoted() {
    let shells = unit_naming_shells();
    // Each sink that names a unit. A sink that leaves the sweep fails here.
    for (group, label) in [
        ("first deploy", "enable-now"),
        ("first deploy", "migrate"),
        ("cutover", "start-candidate"),
        ("cutover", "migrate"),
        ("cutover", "drain-old"),
        ("rollback", "restart-previous"),
        ("rollback", "drain-rolled-back-slot"),
        ("rollback teardown", "teardown-rollback-slot"),
        ("candidate teardown", "teardown-candidate-unit"),
        ("first-deploy teardown", "teardown-candidate-unit"),
        ("sqlite first deploy", "link-data"),
    ] {
        assert!(
            shells.iter().any(|(g, l, _)| g == group && *l == label),
            "{group} op `{label}` does not name a unit: the sweep misses a sink"
        );
    }
    for (group, label, shell) in &shells {
        // Each unit name opens a quoted word, and the word is the whole
        // unit: `'myapp'-blue.service` fails here too.
        assert!(!shell.contains("'myapp'-"), "{group} `{label}`: {shell}");
        for (at, _) in shell.match_indices("myapp-") {
            assert!(
                shell[..at].ends_with('\''),
                "{group} op `{label}` names a unit outside single quotes: {shell}"
            );
            let word = shell[at..].split('\'').next().unwrap_or_default();
            assert!(
                word.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.')),
                "{group} op `{label}` quotes more than the unit: {word:?}"
            );
        }
    }
}

#[test]
fn check_remote_path_refuses_what_a_remote_shell_reads_as_code() {
    for hostile in [
        "/srv/myapp/releases/1/c;touch${IFS}/tmp/pwned;",
        "/srv/myapp/releases/1/autumn-x$(id).toml",
        "/srv/a b",
        "/srv/a\nb",
        "/srv/`id`",
        "/srv/a'b",
        "relative/path",
        "-x",
    ] {
        let err = check_remote_path(hostile).expect_err(hostile);
        assert!(
            matches!(&err, DeployExecError::UploadFailed { remote_path, .. } if remote_path == hostile),
            "{hostile:?}: {err:?}"
        );
    }
    for safe in [
        "/srv/autumn/myapp/releases/20260714T120000Z/autumn-prod.toml",
        "/etc/systemd/system/myapp-blue.service",
        "/etc/systemd/system/mediamtx.service.autumn-new",
        "/srv/a:b/c+d@e",
    ] {
        check_remote_path(safe).unwrap_or_else(|e| panic!("{safe:?}: {e:?}"));
    }
}

#[test]
fn ssh_upload_refuses_a_hostile_path_before_it_runs_scp() {
    let exec = SshExecutor::new(SshTarget::new("203.0.113.10", "root", 22).expect("valid target"));
    // The local file does not exist, so a spawned `scp` would fail with a
    // different message.
    let err = exec
        .upload(
            Path::new("/nonexistent/local"),
            "/srv/myapp/releases/1/c;id;",
            None,
        )
        .expect_err("must refuse");
    let DeployExecError::UploadFailed { message, .. } = err else {
        panic!("expected UploadFailed, got {err:?}");
    };
    assert!(message.contains("not safe for scp"), "{message}");
}

/// The migrate one-shot must resolve its configuration and its RELATIVE paths
/// exactly as the release it gates will, on both deploy paths.
#[test]
fn the_migrate_one_shot_matches_the_slot_unit_directory_and_manifest() {
    let release_dir = "/srv/autumn/myapp/releases/20260714T120000Z";
    let unit = crate::deploy::render_app_unit(&resolved(), release_dir, 3001, SLOT_BLUE);
    for (path, ops) in [
        (
            "first deploy",
            sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n")),
        ),
        (
            "redeploy",
            sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n")),
        ),
    ] {
        let exec = RecordingExecutor::new();
        run_ops(&ops, &exec).expect("recording executor never fails");
        let shell = exec.shell_for("migrate").expect("migrate ran");
        // A transient `systemd-run` unit otherwise starts in the manager's
        // default directory, so a relative database URL (a supported single-host
        // `sqlite://./app.db`) would be migrated in one place and read in
        // another. The unit's own `WorkingDirectory` is the contract to match.
        assert!(
            shell.contains(&format!("--working-directory='{release_dir}'")),
            "{path}: the one-shot must run in the release dir, like the slot \
                 unit: {shell}"
        );
        assert!(
            unit.contains(&format!("WorkingDirectory={release_dir}")),
            "{path}: the slot unit's WorkingDirectory is the contract being \
                 matched: {unit}"
        );
        // …and it must load the same manifest the unit points the app at, so a
        // config-only database topology is not invisible to the migration.
        assert!(
            shell.contains(&format!("--setenv=AUTUMN_MANIFEST_DIR='{release_dir}'")),
            "{path}: the one-shot must load the release's own manifest: {shell}"
        );
        assert!(
            unit.contains(&format!("Environment=AUTUMN_MANIFEST_DIR={release_dir}")),
            "{path}: the slot unit's manifest dir is the contract being matched"
        );
    }
}

/// The fleet parameterisation of the FIRST-deploy path (#1621's rule, now that a
/// first deploy migrates): `Skip` omits ONLY the migrate op and leaves every
/// other step's identity and relative position untouched.
#[test]
fn first_deploy_migrate_skip_omits_only_the_migrate_op() {
    let run = sample_ops_with(
        Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=topsecret\n"),
        MigrateStep::Run,
    );
    let skip = sample_ops_with(
        Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=topsecret\n"),
        MigrateStep::Skip,
    );
    let exec_run = RecordingExecutor::new();
    run_ops(&run, &exec_run).expect("recording executor never fails");
    let exec_skip = RecordingExecutor::new();
    run_ops(&skip, &exec_skip).expect("recording executor never fails");

    let with: Vec<&str> = exec_run
        .run_labels()
        .into_iter()
        .filter(|l| *l != "migrate")
        .collect();
    assert_eq!(
        with,
        exec_skip.run_labels(),
        "Skip must remove the migrate op and nothing else"
    );
    assert!(
        !exec_skip.run_labels().contains(&"migrate"),
        "Skip must not schedule a migration"
    );
}
