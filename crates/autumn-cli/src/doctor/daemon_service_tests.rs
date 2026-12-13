use super::{CheckStatus, DaemonServiceReport, check_daemon_service_impl};

#[test]
fn a_running_daemon_is_reported_with_its_pid_and_endpoint() {
    let detail = check_daemon_service_impl(&DaemonServiceReport {
        service_capable: true,
        daemon: Some((4242, "tcp:127.0.0.1:3000".to_owned())),
        service: None,
        missing_prerequisites: Vec::new(),
    })
    .detail
    .expect("detail");
    assert!(detail.contains("4242"), "{detail}");
    assert!(detail.contains("tcp:127.0.0.1:3000"), "{detail}");
}

#[test]
fn a_registered_service_is_reported_with_its_name_and_state() {
    let detail = check_daemon_service_impl(&DaemonServiceReport {
        service_capable: true,
        daemon: None,
        service: Some(("autumn-demo-a1b2c3d4".to_owned(), "Running".to_owned())),
        missing_prerequisites: Vec::new(),
    })
    .detail
    .expect("detail");
    assert!(detail.contains("autumn-demo-a1b2c3d4"), "{detail}");
    assert!(detail.contains("Running"), "{detail}");
}

#[test]
fn an_unregistered_service_names_the_command_that_registers_one() {
    let detail = check_daemon_service_impl(&DaemonServiceReport {
        service_capable: true,
        ..DaemonServiceReport::default()
    })
    .detail
    .expect("detail");
    assert!(detail.contains("install-service"), "{detail}");
}

#[test]
fn a_platform_without_os_services_says_nothing_about_them() {
    // On Linux/macOS a service is a systemd unit or launchd plist autumn does not write.
    let detail = check_daemon_service_impl(&DaemonServiceReport {
        service_capable: false,
        ..DaemonServiceReport::default()
    })
    .detail
    .expect("detail");
    assert!(!detail.contains("service"), "{detail}");
}

#[test]
fn a_missing_prerequisite_is_reported_without_failing_strict() {
    // A non-elevated shell always lacks the SCM access a service needs, and `--strict` fails on
    // any warning, so a warning would fail every unelevated Windows machine.
    let result = check_daemon_service_impl(&DaemonServiceReport {
        service_capable: true,
        missing_prerequisites: vec!["administrator rights".to_owned()],
        ..DaemonServiceReport::default()
    });
    assert_eq!(result.status, CheckStatus::Pass);
    // Still reported, so a developer meets it before an access-denied error.
    assert!(result.detail.as_deref().unwrap().contains("administrator"));
}

#[test]
fn the_check_never_warns_so_strict_cannot_fail_on_it() {
    // No combination of these inputs may warn: every one is a normal state.
    for service_capable in [true, false] {
        for prerequisites in [vec![], vec!["administrator rights".to_owned()]] {
            for daemon in [None, Some((42, "tcp:127.0.0.1:3000".to_owned()))] {
                let result = check_daemon_service_impl(&DaemonServiceReport {
                    service_capable,
                    daemon,
                    service: None,
                    missing_prerequisites: prerequisites.clone(),
                });
                assert_eq!(
                    result.status,
                    CheckStatus::Pass,
                    "capable={service_capable} prereqs={prerequisites:?}"
                );
            }
        }
    }
}

#[test]
fn a_stopped_daemon_is_not_a_failure() {
    // Most projects never run a daemon, and `doctor --strict` runs in pre-commit gates.
    let result = check_daemon_service_impl(&DaemonServiceReport {
        service_capable: true,
        ..DaemonServiceReport::default()
    });
    assert_eq!(result.status, CheckStatus::Pass);
}

#[test]
fn the_check_keeps_one_stable_name() {
    assert_eq!(
        check_daemon_service_impl(&DaemonServiceReport::default()).name,
        "daemon_service"
    );
}
