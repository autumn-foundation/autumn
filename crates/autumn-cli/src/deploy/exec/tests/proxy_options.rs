//! The proxy-options marker.

use super::*;

// --- proxy-options marker (issue #2074) ----------------------------------

#[test]
fn proxy_options_marker_round_trips_through_serialize_and_parse() {
    // TLS on: `1\t<host>` serializes and parses back to the same options.
    let tls_on = ProxyServiceOptions {
        tls: true,
        host: Some("app.example.com".to_owned()),
    };
    let on_marker = tls_on.marker_value();
    assert_eq!(on_marker, "1\tapp.example.com");
    assert_eq!(
        parse_proxy_options(&on_marker),
        ProxyOptionsMarker::Options(tls_on),
    );

    // TLS off (host removed): `0\t` serializes and parses back to TLS-off.
    let tls_off = ProxyServiceOptions {
        tls: false,
        host: None,
    };
    assert_eq!(tls_off.marker_value(), "0\t");
    assert_eq!(
        parse_proxy_options(&tls_off.marker_value()),
        ProxyOptionsMarker::Options(tls_off.clone()),
    );

    // A surrounding newline (as `cat` would yield through the probe wrapping) is
    // tolerated without dropping the trailing tab of a TLS-off marker.
    assert_eq!(
        parse_proxy_options(&format!("\n{}\n", tls_off.marker_value())),
        ProxyOptionsMarker::Options(tls_off),
    );
}

#[test]
fn record_proxy_options_writes_the_marker_atomically() {
    let cfg = resolved();
    // The op writes a temp file in shared/ and renames it onto shared/proxy-options:
    // atomic on one filesystem, never a truncating `>`.
    let cmd = record_proxy_options(
        &cfg,
        &ProxyServiceOptions {
            tls: true,
            host: Some("app.example.com".to_owned()),
        },
    );
    assert_eq!(cmd.label, "record-proxy-options");
    assert!(
        cmd.shell
            .contains("mktemp '/srv/autumn/myapp/shared/proxy-options.tmp.XXXXXX'"),
        "mktemp's a temp file in the marker's own shared dir: {}",
        cmd.shell,
    );
    assert!(
        cmd.shell.contains("printf '%s' '1\tapp.example.com'"),
        "writes the {{tls}}\\t{{host}} marker value: {}",
        cmd.shell,
    );
    assert!(
        cmd.shell
            .contains("mv -f \"$otmp\" '/srv/autumn/myapp/shared/proxy-options'"),
        "mv's the temp file onto the final marker path (atomic): {}",
        cmd.shell,
    );
    // TLS-off writes the host-less `0\t` form.
    let off = record_proxy_options(
        &cfg,
        &ProxyServiceOptions {
            tls: false,
            host: None,
        },
    );
    assert!(
        off.shell.contains("printf '%s' '0\t'"),
        "TLS-off writes `0\\t` (empty host — a removed host is representable): {}",
        off.shell,
    );
}

#[test]
fn parse_proxy_options_classifies_the_marker_section() {
    // Empty (absent file, or an empty marker) → Absent (proceed as legacy).
    assert_eq!(parse_proxy_options(""), ProxyOptionsMarker::Absent);
    assert_eq!(parse_proxy_options("\n\n"), ProxyOptionsMarker::Absent);

    // TLS-on with a host → Options{tls:true}.
    assert_eq!(
        parse_proxy_options("1\ta.com"),
        ProxyOptionsMarker::Options(ProxyServiceOptions {
            tls: true,
            host: Some("a.com".to_owned()),
        }),
    );
    // TLS-off → Options{tls:false, host:None}.
    assert_eq!(
        parse_proxy_options("0\t"),
        ProxyOptionsMarker::Options(ProxyServiceOptions {
            tls: false,
            host: None,
        }),
    );

    // Fail-closed shapes → Unreadable:
    //  - no tab at all (a fieldless / truncated marker),
    assert_eq!(
        parse_proxy_options("garbage"),
        ProxyOptionsMarker::Unreadable
    );
    //  - a non-{0,1} TLS token,
    assert_eq!(parse_proxy_options("2\tx"), ProxyOptionsMarker::Unreadable);
    //  - TLS-on with an EMPTY host (can't preserve a host we don't have).
    assert_eq!(parse_proxy_options("1\t"), ProxyOptionsMarker::Unreadable);
}

#[test]
fn cutover_records_proxy_options_after_the_marker_commit() {
    // After `commit-markers`, the cutover records the options this deploy registered so
    // the next redeploy can preserve them (#2074).
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");
    let labels = exec.run_labels();
    let commit = labels
        .iter()
        .position(|&l| l == "commit-markers")
        .expect("commit-markers ran");
    let record = labels
        .iter()
        .position(|&l| l == "record-proxy-options")
        .expect("record-proxy-options ran");
    assert!(
        commit < record,
        "record-proxy-options is written after the marker commit: {labels:?}",
    );
    // The default `proxy()` is TLS-off, so the recorded value is `0\t`.
    let shell = exec
        .shell_for("record-proxy-options")
        .expect("record-proxy-options ran");
    assert!(
        shell.contains("printf '%s' '0\t'"),
        "records the TLS-off options the default controller registered: {shell}",
    );
}

#[test]
fn first_deploy_records_proxy_options() {
    // A first deploy writes the marker too, so a new host's redeploys can preserve its
    // options (#2074).
    let ops = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");
    let labels = exec.run_labels();
    let live = labels
        .iter()
        .position(|&l| l == "record-live-slot")
        .expect("record-live-slot ran");
    let record = labels
        .iter()
        .position(|&l| l == "record-proxy-options")
        .expect("record-proxy-options ran on first deploy");
    assert!(
        live < record,
        "record-proxy-options follows record-live-slot on first deploy: {labels:?}",
    );
}

#[test]
fn probe_deploy_state_captures_the_proxy_options_marker() {
    let cfg = resolved();
    // Full probe stdout: mode, list, unit `--http-port`, then the proxy-options
    // section carrying a TLS-on marker.
    let stdout = format!(
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n{}\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n\
             ---autumn-kamal-proxy-options---\n1\tapp.example.com",
        proxy_list_serving("myapp", 3001)
    );
    let exec = RecordingExecutor::new().with_stdout("detect-current", stdout);
    let probe = probe_deploy_state(&cfg, &exec).unwrap();
    assert_eq!(
        probe.last_proxy_options,
        ProxyOptionsMarker::Options(ProxyServiceOptions {
            tls: true,
            host: Some("app.example.com".to_owned()),
        }),
        "the proxy-options marker is captured",
    );
    // The unit `--http-port` section is still cleanly split off from the options.
    assert_eq!(probe.installed_proxy_port, InstalledProxyPort::Port(80));
    let shell = exec.shell_for("detect-current").expect("probe ran");
    assert!(
        shell.contains("---autumn-kamal-proxy-options---")
            && shell.contains("cat '/srv/autumn/myapp/shared/proxy-options'"),
        "probe cats the proxy-options marker behind its delimiter: {shell}",
    );

    // A missing options delimiter (older recorded output) → Absent (legacy).
    let legacy = RecordingExecutor::new().with_stdout(
        "detect-current",
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80",
    );
    assert_eq!(
        probe_deploy_state(&cfg, &legacy)
            .unwrap()
            .last_proxy_options,
        ProxyOptionsMarker::Absent,
        "a missing options delimiter degrades to Absent (proceed as legacy)",
    );

    // Present-but-unparseable marker → Unreadable (fail closed).
    let unreadable = RecordingExecutor::new().with_stdout(
        "detect-current",
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n\
             ---autumn-kamal-proxy-options---\ngarbage",
    );
    assert_eq!(
        probe_deploy_state(&cfg, &unreadable)
            .unwrap()
            .last_proxy_options,
        ProxyOptionsMarker::Unreadable,
        "an unparseable proxy-options marker fails closed as Unreadable",
    );
}

#[test]
fn probe_deploy_state_captures_the_current_release_dir() {
    // `deploy status` needs each host's release, and only the `current` symlink's target
    // says it: the probe body's `version` is the framework crate version. It rides as a
    // fifth section on the existing probe, so `status` costs the round-trip `up` pays and
    // works on hosts deployed before the section existed.
    let cfg = resolved();
    let stdout = format!(
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n{}\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80\n\
             ---autumn-kamal-proxy-options---\n0\t\n\
             ---autumn-current-release---\n/srv/autumn/myapp/releases/20260714T120000Z",
        proxy_list_serving("myapp", 3001)
    );
    let exec = RecordingExecutor::new().with_stdout("detect-current", stdout);
    let probe = probe_deploy_state(&cfg, &exec).unwrap();
    assert_eq!(
        probe.current_release_dir.as_deref(),
        Some("/srv/autumn/myapp/releases/20260714T120000Z"),
    );
    assert_eq!(
        release_id_from_dir(probe.current_release_dir.as_deref().unwrap()),
        Some("20260714T120000Z"),
        "the release id is the release dir's basename"
    );
    // The new delimiter must not leak into the proxy-options section.
    assert_eq!(
        probe.last_proxy_options,
        ProxyOptionsMarker::Options(ProxyServiceOptions {
            tls: false,
            host: None,
        })
    );
    assert_eq!(probe.installed_proxy_port, InstalledProxyPort::Port(80));

    let shell = exec.shell_for("detect-current").expect("probe ran");
    assert!(
        shell.contains("---autumn-current-release---")
            && shell.contains("readlink -f '/srv/autumn/myapp/current'"),
        "probe resolves the current symlink behind its delimiter: {shell}"
    );
    // The label is load-bearing for every exact-vector test and the strict fake's
    // probe allow-list.
    assert_eq!(
        exec.run_labels(),
        vec!["detect-current"],
        "the probe's op label must not change when a section is added"
    );
}

#[test]
fn probe_deploy_state_degrades_when_the_current_release_section_is_missing() {
    // Output with no fifth delimiter (an older host, or a test stubbing only the earlier
    // sections) is unknown, never a guessed release id: drift reporting treats Unknown
    // as its own state, not as drift.
    let cfg = resolved();
    let legacy = RecordingExecutor::new().with_stdout(
        "detect-current",
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n--http-port 80",
    );
    assert!(
        probe_deploy_state(&cfg, &legacy)
            .unwrap()
            .current_release_dir
            .is_none(),
        "a missing fifth delimiter degrades to unknown"
    );

    // Present but empty (`readlink` on a dangling/absent symlink prints nothing).
    let empty = RecordingExecutor::new().with_stdout(
        "detect-current",
        "first\n---autumn-kamal-proxy-list---\n\
             ---autumn-kamal-proxy-unit---\n---autumn-no-proxy-unit---\n\
             ---autumn-kamal-proxy-options---\n\n---autumn-current-release---\n",
    );
    let probe = probe_deploy_state(&cfg, &empty).unwrap();
    assert_eq!(probe.mode, DeployMode::First);
    assert!(
        probe.current_release_dir.is_none(),
        "an empty current section is unknown, not an empty release id"
    );
}

// Linux-only, with the two tests below: they run the probe shell with GNU
// `readlink -f` and make symlinks with `std::os::unix::fs`. The deploy target
// is Ubuntu.

/// Runs the real `detect-current` shell on a local `app_dir`. Returns the
/// parsed probe (#2277).
#[cfg(target_os = "linux")]
fn probe_local_app_dir(app_dir: &Path) -> (ResolvedDeployConfig, DeployProbe) {
    let mut cfg = resolved();
    cfg.app_dir = app_dir.to_str().expect("utf-8 temp dir").to_owned();
    let render = RecordingExecutor::new();
    probe_deploy_state(&cfg, &render).expect("probe renders");
    let shell = render.shell_for("detect-current").expect("probe ran");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&shell)
        .output()
        .expect("run probe shell");
    assert!(
        out.status.success(),
        "probe shell must not fail: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let replay = RecordingExecutor::new().with_stdout("detect-current", stdout);
    let probe = probe_deploy_state(&cfg, &replay).expect("probe parses");
    (cfg, probe)
}

/// Makes `{root}/{name}` with the directories `releases/r1/sub` and
/// `releases2/r1`, and the file `releases/file`. Links `current` to `target`.
#[cfg(target_os = "linux")]
fn app_dir_with_current(root: &Path, name: &str, target: &Path) -> std::path::PathBuf {
    let app = root.join(name);
    std::fs::create_dir_all(app.join("releases/r1/sub")).expect("mk release");
    std::fs::create_dir_all(app.join("releases2/r1")).expect("mk sibling");
    std::fs::write(app.join("releases/file"), b"").expect("mk file");
    std::os::unix::fs::symlink(target, app.join("current")).expect("link current");
    app
}

#[cfg(target_os = "linux")]
#[test]
fn probe_names_a_release_only_when_current_resolves_to_a_release_dir() {
    // #2277: `readlink -f` resolves a dangling link, so the probe named a
    // release that is not installed. Only a directory directly in `releases/`
    // is a release. Mode detection must not change.
    let tree = tempfile::tempdir().expect("temp dir");
    let root = tree.path();
    let outside = root.join("outside/r9");
    std::fs::create_dir_all(&outside).expect("mk outside dir");

    let rows: [(&str, &Path, Option<&str>); 7] = [
        ("relative", Path::new("releases/r1"), Some("r1")),
        ("dangling", Path::new("releases/gone"), None),
        ("outside", &outside, None),
        ("file", Path::new("releases/file"), None),
        ("releases-root", Path::new("releases"), None),
        ("deep", Path::new("releases/r1/sub"), None),
        ("sibling", Path::new("releases2/r1"), None),
    ];
    for (name, target, want) in rows {
        let (_, probe) = probe_local_app_dir(&app_dir_with_current(root, name, target));
        assert!(
            matches!(probe.mode, DeployMode::Redeploy { .. }),
            "{name}: `[ -L current ]` still decides the mode"
        );
        assert_eq!(
            probe
                .current_release_dir
                .as_deref()
                .and_then(release_id_from_dir),
            want,
            "{name}: {:?}",
            probe.current_release_dir
        );
    }

    // An absolute link into the tree resolves.
    let abs = root.join("absolute");
    let (_, probe) = probe_local_app_dir(&app_dir_with_current(
        root,
        "absolute",
        &abs.join("releases/r1"),
    ));
    assert_eq!(
        probe
            .current_release_dir
            .as_deref()
            .and_then(release_id_from_dir),
        Some("r1")
    );

    // A symlinked `app_dir` is not drift. The shell resolves both paths the
    // same way.
    let real = app_dir_with_current(root, "real", Path::new("releases/r1"));
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&real, &alias).expect("link app dir");
    let (_, probe) = probe_local_app_dir(&alias);
    assert_eq!(
        probe
            .current_release_dir
            .as_deref()
            .and_then(release_id_from_dir),
        Some("r1"),
        "a symlinked app dir still names its release"
    );

    // A symlinked `releases/` directory is not drift.
    let store = root.join("store");
    std::fs::create_dir_all(store.join("r2")).expect("mk store release");
    let linked = root.join("linked");
    std::fs::create_dir_all(&linked).expect("mk app dir");
    std::os::unix::fs::symlink(&store, linked.join("releases")).expect("link releases");
    std::os::unix::fs::symlink("releases/r2", linked.join("current")).expect("link current");
    let (_, probe) = probe_local_app_dir(&linked);
    assert_eq!(
        probe
            .current_release_dir
            .as_deref()
            .and_then(release_id_from_dir),
        Some("r2"),
        "a symlinked releases dir still names its release"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_dangling_current_is_state_drift_end_to_end() {
    // #2277: probe shell → `HostStatus` → `fleet_drift`. A dangling `current`
    // must give `DRIFT_RELEASE_UNREADABLE`. Then `deploy status --strict` fails.
    use crate::deploy::fleet::{DRIFT_RELEASE_UNREADABLE, HostStatus, ReleaseId, fleet_drift};

    let tree = tempfile::tempdir().expect("temp dir");
    let app = app_dir_with_current(tree.path(), "app", Path::new("releases/gone"));
    let (cfg, deploy) = probe_local_app_dir(&app);
    let probe = HostStatusProbe {
        deploy,
        ready_code: Some(200),
        shared_maintenance_flag: false,
        maintenance: MaintenanceStatus::Off,
        maintenance_flag_source: MaintenanceFlagSource::Shared,
        last_deploy: None,
    };
    let status = HostStatus::from_probe(&cfg, 3000, &probe);
    assert_eq!(
        status.release,
        ReleaseId::Unknown,
        "the status names no release"
    );

    // `contains`, not equality: the shell also reads this machine's proxy unit,
    // which can add other drift rows.
    let report = fleet_drift(&[status]);
    assert!(
        report
            .state_drift
            .contains(&("203.0.113.10".to_owned(), DRIFT_RELEASE_UNREADABLE)),
        "{:?}",
        report.state_drift
    );
    assert!(report.drifted(), "`--strict` must exit non-zero");
}

/// Full five-section `detect-current` stdout for a redeploy host on `release`.
fn status_probe_stdout(release: &str, live_port: u16) -> String {
    format!(
        "redeploy:blue\t{live_port}\n---autumn-kamal-proxy-list---\n{}\n\
             ---autumn-kamal-proxy-unit---\n--http-port 3000\n\
             ---autumn-kamal-proxy-options---\n0\t\n\
             ---autumn-current-release---\n/srv/autumn/myapp/releases/{release}",
        proxy_list_serving("myapp", live_port)
    )
}

/// #1621 AC-6, third per-host fact. `deploy status` must report the last
/// deploy RESULT, and no other on-host artefact answers it — `current`,
/// `live-slot` and `previous-release` all describe which release a host
/// serves, never how it got there, so a cleanly compensated halt reads back as
/// a healthy converged fleet. The marker is written by the ops that COMPLETE a
/// cutover, so it rides on round-trips that already happen.
#[test]
fn the_cutover_and_the_rollback_record_the_last_deploy_result() {
    let cfg = resolved();
    let marker = "'/srv/autumn/myapp/shared/last-deploy'";

    // `commit-markers` records "deployed", and so does `record-proxy-options`: it is the
    // last marker write on both forward paths, and a first deploy has no `commit-markers`.
    let ops = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let exec = RecordingExecutor::new();
    run_ops(&ops, &exec).expect("recording executor never fails");
    for label in ["commit-markers", "record-proxy-options"] {
        let shell = exec.shell_for(label).expect("op ran");
        assert!(
            shell.contains("mktemp '/srv/autumn/myapp/shared/last-deploy.tmp.XXXXXX'")
                && shell.contains(&format!("mv -f \"$rtmp\" {marker}")),
            "{label} must write the last-deploy marker atomically: {shell}"
        );
        assert!(
            shell.contains("printf '%s\\t%s' 'deployed'")
                && shell.contains("date -u +%Y-%m-%dT%H:%M:%SZ"),
            "{label} must record `deployed` plus a UTC timestamp: {shell}"
        );
        // Advisory: the fleet driver will not auto-roll-back from a `commit-markers`
        // failure, so a status field must never be able to cause one.
        assert!(
            shell.contains("|| true; }"),
            "the last-deploy write must be advisory, never able to fail its op: {shell}"
        );
    }

    // A first deploy takes the same `record-proxy-options` route.
    let first = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let first_exec = RecordingExecutor::new();
    run_ops(&first, &first_exec).expect("recording executor never fails");
    let first_record = first_exec
        .shell_for("record-proxy-options")
        .expect("first deploy records proxy options");
    assert!(
        first_record.contains("printf '%s\\t%s' 'deployed'") && first_record.contains(marker),
        "a first deploy must record its result too: {first_record}"
    );

    // A rollback records `rolled back` through the same op, so a compensated host stays
    // distinguishable from a deployed one after the rollout's output is gone.
    let rb_exec = RecordingExecutor::new().with_stdout(
        "resolve-previous",
        "prev:/srv/autumn/myapp/releases/20260713T090000Z\tblue\t3001",
    );
    let target = resolve_rollback_target(&cfg, 3000, &rb_exec).expect("previous release resolves");
    let rb_ops = rollback_ops(&cfg, &proxy(), &target);
    run_ops(&rb_ops, &rb_exec).expect("recording executor never fails");
    let rb = rb_exec
        .shell_for("commit-markers")
        .expect("commit-markers ran");
    assert!(
        rb.contains("printf '%s\\t%s' 'rolled back'") && rb.contains(marker),
        "a rollback must record `rolled back`, not `deployed`: {rb}"
    );
}

#[test]
fn the_status_probe_reads_the_last_deploy_marker_and_degrades_to_unknown() {
    // The marker rides the existing status round-trip: `deploy status` runs fleet-wide
    // mid-incident, so a new per-host ssh would be paid N times.
    let cfg = resolved();
    let probe_with = |stdout: &str| {
        let exec = RecordingExecutor::new()
            .with_stdout(
                "detect-current",
                status_probe_stdout("20260714T120000Z", 3001),
            )
            .with_stdout("probe-host-status", stdout.to_owned());
        (probe_host_status(&cfg, 3000, &exec).unwrap(), exec)
    };

    let (probe, exec) = probe_with(
        "200\n---autumn-host-status---\n\n---autumn-host-status---\n\
             rolled back\t2026-07-14T12:31:10Z",
    );
    assert_eq!(
        probe.last_deploy,
        Some(LastDeploy {
            result: "rolled back".to_owned(),
            at: Some("2026-07-14T12:31:10Z".to_owned()),
        })
    );
    let shell = exec
        .shell_for("probe-host-status")
        .expect("status probe ran");
    assert!(
        shell.contains("cat '/srv/autumn/myapp/shared/last-deploy'"),
        "the marker is read from the release-independent shared dir: {shell}"
    );
    assert_eq!(
        exec.run_labels(),
        vec!["detect-current", "probe-host-status"]
    );

    // A marker that predates the timestamp field still reports its result.
    let (older, _) =
        probe_with("200\n---autumn-host-status---\n\n---autumn-host-status---\ndeployed");
    assert_eq!(
        older.last_deploy,
        Some(LastDeploy {
            result: "deployed".to_owned(),
            at: None,
        })
    );

    // Absent/empty marker, and a host whose probe shape predates the section:
    // both are "we could not tell", never a fabricated result.
    for stdout in [
        "200\n---autumn-host-status---\n\n---autumn-host-status---\n",
        "200\n---autumn-host-status---\nmaintenance-on",
    ] {
        let (unknown, _) = probe_with(stdout);
        assert_eq!(
            unknown.last_deploy, None,
            "an unreadable marker must not be reported as a result: {stdout:?}"
        );
    }
}

#[test]
fn probe_host_status_consults_the_live_slot_unit_for_the_maintenance_flag_path() {
    // A slot unit rendered before #1621 has no `AUTUMN_MAINTENANCE_FLAG_FILE` line, so
    // its app polls the release-local `tmp/autumn-maintenance.json`, and the shared path's
    // state is wrong for it. The probe asks the live slot unit which file the app polls,
    // resolving it as `maintenance::flag_file_path_from` does (the override, else
    // `WorkingDirectory` plus the legacy relative path), and reports that file.
    let cfg = resolved();
    let exec = RecordingExecutor::new()
        .with_stdout("detect-current", status_probe_stdout(RELEASE_ID, 3001))
        .with_stdout("probe-host-status", "200\n---autumn-host-status---\n");
    probe_host_status(&cfg, 3000, &exec).expect("status probe runs");
    let shell = exec
        .shell_for("probe-host-status")
        .expect("status probe ran");
    assert!(
        shell.contains("'/etc/systemd/system/myapp-blue.service'"),
        "the status probe must read the LIVE SLOT UNIT to learn which flag file \
             the running app polls: {shell}"
    );
    assert!(
        shell.contains(autumn_web::maintenance::MAINTENANCE_FLAG_FILE_ENV),
        "the probe must resolve the unit's flag-file override: {shell}"
    );
    assert!(
        shell.contains(autumn_web::maintenance::MAINTENANCE_FLAG_FILE),
        "the probe must fall back to the legacy cwd-relative path for a unit \
             that declares no override: {shell}"
    );
    assert_eq!(
        exec.run_labels(),
        vec!["detect-current", "probe-host-status"],
        "`deploy status` must never mutate a host"
    );
}

#[test]
fn the_status_read_and_the_maintenance_write_resolve_the_flag_with_one_shell() {
    // `deploy status` reads the flag file the live slot unit polls and `deploy
    // maintenance` writes it, through one shell fragment. After a flip whose
    // `commit-markers` failed, `current` names another release than the running unit,
    // so a path derived from `current` would let `maintenance on` succeed while the app
    // keeps serving.
    let cfg = resolved();
    let exec = RecordingExecutor::new()
        .with_stdout("detect-current", status_probe_stdout(RELEASE_ID, 3001))
        .with_stdout("probe-host-status", "200\n---autumn-host-status---\n")
        .with_stdout(
            "detect-maintenance-flag",
            "/srv/autumn/myapp/releases/r9/tmp/autumn-maintenance.json\n",
        );
    probe_host_status(&cfg, 3000, &exec).expect("status probe runs");
    let status_shell = exec
        .shell_for("probe-host-status")
        .expect("status probe ran");
    let resolution = live_maintenance_flag_shell(&cfg, SLOT_BLUE);
    assert!(
        status_shell.contains(&resolution),
        "`deploy status` must resolve the flag through the shared fragment: \
             {status_shell}"
    );

    let flag = probe_live_maintenance_flag(&cfg, SLOT_BLUE, &exec)
        .expect("the flag probe runs")
        .expect("the unit resolved a path");
    assert_eq!(
        exec.shell_for("detect-maintenance-flag"),
        Some(resolution),
        "the write path must run the SAME resolution, not a second copy of it"
    );
    assert_eq!(
        flag.path, "/srv/autumn/myapp/releases/r9/tmp/autumn-maintenance.json",
        "the resolved path is the unit's, whatever `current` happens to say"
    );
    assert!(!flag.present, "no sentinel line means the file is absent");

    // Fails closed: an unreadable unit prints nothing, and that is never
    // degraded into "the shared path".
    let blank = RecordingExecutor::new().with_stdout("detect-maintenance-flag", "");
    assert_eq!(
        probe_live_maintenance_flag(&cfg, SLOT_BLUE, &blank).expect("the probe runs"),
        None,
        "an unreadable unit proves nothing about which file the app polls"
    );
}

/// Build a `probe-host-status` capture from its four sections: the `/ready`
/// code, the shared-flag sentinel, the last-deploy marker, and the resolved
/// unit flag path + its own presence sentinel.
fn host_status_capture(ready: &str, shared_on: bool, unit_section: &str) -> String {
    format!(
        "{ready}\n{HOST_STATUS_DELIM}\n{shared}\n{HOST_STATUS_DELIM}\n\n{unit_section}",
        shared = if shared_on {
            MAINTENANCE_ON_SENTINEL
        } else {
            ""
        },
    )
}

#[test]
fn probe_host_status_reports_the_flag_state_the_running_unit_observes() {
    // The reported state is the one the running unit sees, not the shared path's.
    let cfg = resolved();
    let legacy_flag = format!(
        "{RELEASE_DIR}/{}",
        autumn_web::maintenance::MAINTENANCE_FLAG_FILE
    );
    let probe_with_sections = |shared_on: bool, unit_section: String| {
        let exec = RecordingExecutor::new()
            .with_stdout("detect-current", status_probe_stdout(RELEASE_ID, 3001))
            .with_stdout(
                "probe-host-status",
                host_status_capture("200", shared_on, &unit_section),
            );
        probe_host_status(&cfg, 3000, &exec).expect("status probe runs")
    };

    // 1. A pre-#1621 unit with the legacy flag present and the shared flag absent: the
    //    app is maintained.
    let maintained = probe_with_sections(
        false,
        format!("{HOST_STATUS_DELIM}\n{legacy_flag}\n{MAINTENANCE_ON_SENTINEL}"),
    );
    assert_eq!(maintained.maintenance, MaintenanceStatus::On);
    assert_eq!(
        maintained.maintenance_flag_source,
        MaintenanceFlagSource::Unshared,
        "a unit with no override polls a path the fleet switch does not own",
    );

    // 2. The same host after a `maintenance on` whose legacy write failed: the shared
    //    flag exists but the app never sees it and still takes traffic, so `off`.
    let shared_only = probe_with_sections(true, format!("{HOST_STATUS_DELIM}\n{legacy_flag}\n"));
    assert_eq!(shared_only.maintenance, MaintenanceStatus::Off);
    assert_eq!(
        shared_only.maintenance_flag_source,
        MaintenanceFlagSource::Unshared
    );

    // 3. A #1621 unit: the resolved path is the shared one.
    let shared_path = cfg.maintenance_flag_file();
    let modern = probe_with_sections(
        true,
        format!("{HOST_STATUS_DELIM}\n{shared_path}\n{MAINTENANCE_ON_SENTINEL}"),
    );
    assert_eq!(modern.maintenance, MaintenanceStatus::On);
    assert_eq!(
        modern.maintenance_flag_source,
        MaintenanceFlagSource::Shared
    );
    let cleared = probe_with_sections(false, format!("{HOST_STATUS_DELIM}\n{shared_path}\n"));
    assert_eq!(cleared.maintenance, MaintenanceStatus::Off);
    assert_eq!(
        cleared.maintenance_flag_source,
        MaintenanceFlagSource::Shared
    );
}

#[test]
fn probe_host_status_fails_closed_when_the_flag_path_cannot_be_proved() {
    // When the live slot unit cannot be read, the CLI cannot say which file the app
    // polls: Unknown, never a confident on/off, even with the shared flag set.
    let cfg = resolved();
    for unit_section in [
        // No unit section at all (a capture from a CLI predating this probe).
        String::new(),
        // Section present but empty: no unit file on the host.
        format!("{HOST_STATUS_DELIM}\n"),
        // Section present but the path line is blank: the unit declared neither
        // an override nor a `WorkingDirectory`, so nothing was probed.
        format!("{HOST_STATUS_DELIM}\n   \n"),
    ] {
        let exec = RecordingExecutor::new()
            .with_stdout("detect-current", status_probe_stdout(RELEASE_ID, 3001))
            .with_stdout(
                "probe-host-status",
                host_status_capture("200", true, &unit_section),
            );
        let probe = probe_host_status(&cfg, 3000, &exec).expect("status probe runs");
        assert_eq!(
            probe.maintenance,
            MaintenanceStatus::Unknown,
            "an unprovable flag path must not render as a confident on/off: \
                 {unit_section:?}"
        );
        assert_eq!(
            probe.maintenance_flag_source,
            MaintenanceFlagSource::Unknown
        );
    }
}

#[test]
fn probe_host_status_reads_readiness_and_maintenance_off_the_live_slot() {
    // `deploy status` needs two facts `up` must not pay for: the live slot's `/ready`
    // code and whether the shared maintenance flag exists. They ride their own
    // round-trip, so `probe_deploy_state` (and every `deploy up`) is unchanged.
    let cfg = resolved();
    let exec = RecordingExecutor::new()
        .with_stdout(
            "detect-current",
            status_probe_stdout("20260714T120000Z", 3001),
        )
        .with_stdout(
            "probe-host-status",
            format!(
                "200\n---autumn-host-status---\nmaintenance-on\n---autumn-host-status---\n\n\
                     ---autumn-host-status---\n{}\nmaintenance-on",
                resolved().maintenance_flag_file()
            ),
        );
    let probe = probe_host_status(&cfg, 3000, &exec).unwrap();
    assert_eq!(probe.ready_code, Some(200));
    assert!(probe.shared_maintenance_flag);
    assert_eq!(probe.maintenance, MaintenanceStatus::On);
    assert_eq!(
        probe.deploy.current_release_dir.as_deref(),
        Some("/srv/autumn/myapp/releases/20260714T120000Z")
    );

    // It polls the live slot's loopback port (blue = public + 1): the public port is
    // kamal-proxy's and would report the proxy's health, not the release's.
    let shell = exec
        .shell_for("probe-host-status")
        .expect("status probe ran");
    assert!(
        shell.contains("http://127.0.0.1:3001/ready"),
        "readiness is polled on the live slot's loopback port: {shell}"
    );
    // Bounded, so one hung app cannot stall a fleet-wide status.
    assert!(shell.contains("-m 5"), "the curl must be bounded: {shell}");
    // The flag is read from the release-independent shared path: a release dir would
    // read "off" on every host after a cutover.
    assert!(
        shell.contains("'/srv/autumn/myapp/shared/autumn-maintenance.json'"),
        "the maintenance flag is read from the shared dir: {shell}"
    );
    assert!(
        !shell.contains("/releases/"),
        "the status probe must not look for a release-scoped flag: {shell}"
    );
    assert_eq!(
        exec.run_labels(),
        vec!["detect-current", "probe-host-status"],
        "`deploy status` must never mutate a host"
    );
}

#[test]
fn probe_host_status_degrades_to_unknown_readiness_rather_than_failing() {
    // No `curl`, a refused connection or a timeout writes `000` or nothing: unknown, not
    // an HTTP status. Failing the probe would make `deploy status` useless on exactly
    // the broken host it exists to surface.
    let cfg = resolved();
    for capture in [
        "000\n---autumn-host-status---\n",
        "---autumn-host-status---\n",
        "",
    ] {
        let exec = RecordingExecutor::new()
            .with_stdout("detect-current", status_probe_stdout("r1", 3001))
            .with_stdout("probe-host-status", capture);
        let probe = probe_host_status(&cfg, 3000, &exec).unwrap();
        assert_eq!(
            probe.ready_code, None,
            "capture {capture:?} must degrade to unknown readiness"
        );
        assert!(
            !probe.shared_maintenance_flag,
            "no sentinel means the shared flag is absent, never unknown-as-on"
        );
        // With no unit section the verdict is Unknown, not a confident `off`.
        assert_eq!(probe.maintenance, MaintenanceStatus::Unknown);
    }
}

#[test]
fn probe_host_status_polls_the_slot_the_proxy_is_actually_serving() {
    // The live-slot marker can drift from what kamal-proxy serves (an interrupted
    // post-flip marker write). `status` reconciles like the rollout path; polling the
    // marker's slot would report the idle release's readiness.
    let cfg = resolved();
    let drifted = format!(
        "redeploy:blue\t3001\n---autumn-kamal-proxy-list---\n{}\n\
             ---autumn-kamal-proxy-unit---\n--http-port 3000\n\
             ---autumn-kamal-proxy-options---\n0\t\n\
             ---autumn-current-release---\n/srv/autumn/myapp/releases/r1",
        // the proxy is serving GREEN (public + 2) while the marker says blue
        proxy_list_serving("myapp", 3002)
    );
    let exec = RecordingExecutor::new()
        .with_stdout("detect-current", drifted)
        .with_stdout("probe-host-status", "200\n---autumn-host-status---\n");
    let probe = probe_host_status(&cfg, 3000, &exec).unwrap();
    let reconcile = probe
        .reconcile(&cfg, 3000)
        .expect("a redeploy host reconciles");
    assert_eq!(reconcile.live_slot, SLOT_GREEN);
    assert!(reconcile.repair, "the disagreement is reported as drift");
    let shell = exec
        .shell_for("probe-host-status")
        .expect("status probe ran");
    assert!(
        shell.contains("http://127.0.0.1:3002/ready"),
        "readiness must follow the PROXY's slot, not the marker's: {shell}"
    );
}

#[test]
fn release_id_from_dir_takes_the_basename_and_rejects_junk() {
    assert_eq!(
        release_id_from_dir("/srv/autumn/myapp/releases/20260714T120000Z"),
        Some("20260714T120000Z")
    );
    // Trailing slash (some readlink/shell shapes) still yields the id.
    assert_eq!(
        release_id_from_dir("/srv/autumn/myapp/releases/20260714T120000Z/"),
        Some("20260714T120000Z")
    );
    assert_eq!(release_id_from_dir(""), None);
    assert_eq!(release_id_from_dir("/"), None);
}

#[test]
fn a_controller_with_no_compat_probe_is_never_gated_or_probed() {
    // A controller with no compat probe (e.g. one that provisions its own pinned binary)
    // is never gated and runs no remote command.
    struct NoProbeController;
    impl ProxyController for NoProbeController {
        fn ensure_installed_ops(&self, _public_port: u16) -> Vec<DeployOp> {
            Vec::new()
        }
        fn route_op(&self, _service: &str, _upstream: &str) -> DeployOp {
            DeployOp::Run(RemoteCommand::new("noop", "true"))
        }
        fn flip_op(&self, _service: &str, _new_upstream: &str) -> DeployOp {
            DeployOp::Run(RemoteCommand::new("noop", "true"))
        }
        fn deregister_op(&self, _service: &str) -> DeployOp {
            DeployOp::Run(RemoteCommand::new("noop", "true"))
        }
        // compat_probe() and binary_install_ops() use the trait defaults → None.
    }
    let exec = RecordingExecutor::new();
    assert_eq!(
        assess_proxy_readiness(&NoProbeController, &exec, ProxyProvisioning::Auto)
            .expect("a controller with no probe is never gated"),
        ProxyReadiness::Ready
    );
    assert!(
        exec.run_labels().is_empty(),
        "no probe declared → no remote command runs"
    );
}

#[test]
fn a_drifted_cli_surface_fails_closed_with_the_flag_and_the_pin() {
    // #2053: a kamal-proxy that renamed --drain-timeout fails closed with an actionable
    // message before any cutover op runs.
    let drifted = compatible_deploy_help().replace("--drain-timeout", "--drain-window");
    let exec = RecordingExecutor::new().with_stdout("proxy-compat-probe", drifted);
    let err = assess_proxy_readiness(&proxy(), &exec, ProxyProvisioning::Auto)
        .expect_err("a drifted CLI surface must fail closed");
    match err {
        DeployExecError::ProxyIncompatible { message } => {
            assert!(
                message.contains("--drain-timeout"),
                "names the flag: {message}"
            );
            assert!(message.contains("v0.9.2"), "names the pin: {message}");
            assert!(
                message.contains("before any cutover"),
                "states nothing was cut over: {message}",
            );
        }
        other => panic!("expected ProxyIncompatible, got {other:?}"),
    }
}

#[test]
fn pre_migrate_labels_match_both_builders() {
    // `PRE_MIGRATE_LABELS` lets the fleet summary say no migration ran on a rollout that
    // died earlier. Derive the real pre-`migrate` prefix from both builders, so a moved,
    // added or renamed op fails here instead of making the summary wrong.
    let first = sample_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    let redeploy = sample_cutover_ops(Secret::new("AUTUMN_SECURITY__SIGNING_SECRET=x\n"));
    for (path, ops) in [("first deploy", &first), ("redeploy", &redeploy)] {
        let labels: Vec<&str> = ops.iter().map(DeployOp::label).collect();
        let migrate = labels
            .iter()
            .position(|l| *l == "migrate")
            .unwrap_or_else(|| panic!("{path} runs a migration: {labels:?}"));
        for label in &labels[..migrate] {
            assert!(
                PRE_MIGRATE_LABELS.contains(label),
                "{path}: `{label}` runs before `migrate` but is missing from \
                     PRE_MIGRATE_LABELS — a host that failed there would be reported as \
                     having moved the schema"
            );
        }
        for label in &labels[migrate..] {
            assert!(
                !PRE_MIGRATE_LABELS.contains(label),
                "{path}: `{label}` runs at or after `migrate` but is listed as \
                     PRE-migrate — a host that failed there would be reported as NOT \
                     having moved the schema, which is the dangerous direction"
            );
        }
    }
    // The driver splices host preparation (#1607) and the marker repair ahead of
    // everything, so both are pre-migrate even though no builder emits them.
    assert!(failed_before_migrating("install-proxy"));
    assert!(failed_before_migrating(LIVE_SLOT_REPAIR_LABEL));
    // The MediaMTX binary install (#1974) is spliced the same way.
    assert!(failed_before_migrating(
        crate::deploy::media::MEDIA_INSTALL_BINARY_LABEL
    ));
    // Anything unrecognised errs toward "the schema may have moved".
    assert!(!failed_before_migrating("readiness-gate"));
    assert!(!failed_before_migrating("some-future-op"));
}
