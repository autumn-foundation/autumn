use super::{CheckResult, CheckStatus, media_check_result, media_doctor_tasks, media_ssh_target};
use crate::deploy::exec::test_support::RecordingExecutor;
use crate::deploy::media::{
    CHECK_FFMPEG_PREFLIGHT, CHECK_MEDIAMTX_BINARY, CHECK_MEDIAMTX_PORTS_AVAILABLE,
    CHECK_MEDIAMTX_PORTS_DISTINCT, CHECK_MEDIAMTX_PORTS_MATCH_BASES, CHECK_RECORDINGS_DIR_WRITABLE,
    MediaMtxHostConfig,
};
use autumn_web::config::DeployConfig;

fn enabled() -> MediaMtxHostConfig {
    MediaMtxHostConfig {
        enabled: true,
        ..MediaMtxHostConfig::default()
    }
}

fn run(tasks: Vec<super::DoctorTask>) -> Vec<CheckResult> {
    tasks.into_iter().map(|task| task()).collect()
}

fn status_of(results: &[CheckResult], name: &str) -> CheckStatus {
    results
        .iter()
        .find(|result| result.name == name)
        .unwrap_or_else(|| panic!("no `{name}` result in {results:?}"))
        .status
        .clone()
}

/// A healthy host: every probe answers as a passing one would.
fn healthy_host() -> RecordingExecutor {
    RecordingExecutor::new()
        .with_stdout("media-ffmpeg-preflight", "ffmpeg version 6.1")
        .with_stdout("media-mediamtx-binary", "absent")
        .with_stdout("media-recordings-dir", "present")
        .with_stdout(
            "media-ports",
            "tcp LISTEN 0 128 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=5,fd=3))\n",
        )
}

#[test]
fn media_check_result_maps_pass_deferred_and_fail() {
    let check = |passed, deferred| crate::deploy::PreflightCheck {
        name: CHECK_FFMPEG_PREFLIGHT,
        scope: None,
        passed,
        deferred,
        detail: "d".to_owned(),
        hint: None,
    };
    assert_eq!(
        media_check_result(check(true, false)).status,
        CheckStatus::Pass
    );
    assert_eq!(
        media_check_result(check(false, true)).status,
        CheckStatus::Warn
    );
    assert_eq!(
        media_check_result(check(false, false)).status,
        CheckStatus::Fail
    );
    assert_eq!(
        media_check_result(check(true, false)).name,
        CHECK_FFMPEG_PREFLIGHT
    );
}

#[test]
fn offline_runs_only_the_pure_checks() {
    let results = run(media_doctor_tasks::<
        RecordingExecutor,
        fn() -> RecordingExecutor,
    >(&enabled(), "/usr/bin/ffmpeg", None));
    let names: Vec<_> = results.iter().map(|result| result.name).collect();
    assert_eq!(
        names,
        [
            CHECK_MEDIAMTX_PORTS_DISTINCT,
            CHECK_MEDIAMTX_PORTS_MATCH_BASES
        ]
    );
    assert!(
        results
            .iter()
            .all(|result| result.status == CheckStatus::Pass)
    );
}

#[test]
fn offline_catches_a_port_clash() {
    let cfg = MediaMtxHostConfig {
        hls_port: 1935,
        ..enabled()
    };
    let results = run(media_doctor_tasks::<
        RecordingExecutor,
        fn() -> RecordingExecutor,
    >(&cfg, "/usr/bin/ffmpeg", None));
    assert_eq!(
        status_of(&results, CHECK_MEDIAMTX_PORTS_DISTINCT),
        CheckStatus::Fail
    );
}

#[test]
fn online_runs_all_six_over_the_executor() {
    let results = run(media_doctor_tasks(
        &enabled(),
        "/usr/bin/ffmpeg",
        Some(Ok(healthy_host)),
    ));
    for name in [
        CHECK_MEDIAMTX_PORTS_DISTINCT,
        CHECK_MEDIAMTX_PORTS_MATCH_BASES,
        CHECK_FFMPEG_PREFLIGHT,
        CHECK_MEDIAMTX_BINARY,
        CHECK_RECORDINGS_DIR_WRITABLE,
        CHECK_MEDIAMTX_PORTS_AVAILABLE,
    ] {
        assert_eq!(
            status_of(&results, name),
            CheckStatus::Pass,
            "{name}: {results:?}"
        );
    }
    assert_eq!(results.len(), 6);
}

#[test]
fn online_shows_a_deferred_ffmpeg_path_as_a_warning() {
    let results = run(media_doctor_tasks(
        &enabled(),
        "${AUTUMN_MEDIA__FFMPEG__BIN}",
        Some(Ok(healthy_host)),
    ));
    assert_eq!(
        status_of(&results, CHECK_FFMPEG_PREFLIGHT),
        CheckStatus::Warn
    );
}

#[test]
fn online_fails_each_host_check_when_there_is_no_single_host() {
    let results = run(media_doctor_tasks::<
        RecordingExecutor,
        fn() -> RecordingExecutor,
    >(
        &enabled(),
        "/usr/bin/ffmpeg",
        Some(Err("needs one host".to_owned())),
    ));
    for name in [
        CHECK_FFMPEG_PREFLIGHT,
        CHECK_MEDIAMTX_BINARY,
        CHECK_RECORDINGS_DIR_WRITABLE,
        CHECK_MEDIAMTX_PORTS_AVAILABLE,
    ] {
        assert_eq!(status_of(&results, name), CheckStatus::Fail, "{name}");
    }
    assert_eq!(results.len(), 6, "the pure checks still run");
}

#[test]
fn media_ssh_target_needs_exactly_one_host() {
    let deploy = DeployConfig {
        user: "deployer".to_owned(),
        ssh_port: 2222,
        ..DeployConfig::default()
    };
    let one = media_ssh_target(&Ok(vec!["app.example.com".to_owned()]), &deploy)
        .expect("one host is a target");
    assert_eq!(one.host.as_str(), "app.example.com");
    assert_eq!(one.user.as_str(), "deployer");
    assert_eq!(one.port, 2222);

    let two = vec!["a.example.com".to_owned(), "b.example.com".to_owned()];
    assert!(media_ssh_target(&Ok(two), &deploy).is_err());
    assert!(media_ssh_target(&Ok(Vec::new()), &deploy).is_err());
    assert_eq!(
        media_ssh_target(&Err("bad hosts".to_owned()), &deploy).unwrap_err(),
        "bad hosts"
    );
}

#[test]
fn media_ssh_target_refuses_an_option_shaped_user_or_host() {
    // `ssh` would read these as options, not as a destination.
    let bad_user = DeployConfig {
        user: "-oProxyCommand=touch /tmp/x".to_owned(),
        ..DeployConfig::default()
    };
    let err = media_ssh_target(&Ok(vec!["app.example.com".to_owned()]), &bad_user)
        .expect_err("an option-shaped user is refused");
    assert!(err.contains("`[deploy] user`"), "{err}");
    let deploy = DeployConfig::default();
    let err = media_ssh_target(&Ok(vec!["-oProxyCommand=x".to_owned()]), &deploy)
        .expect_err("an option-shaped host is refused");
    assert!(err.contains("`[deploy] host`"), "{err}");
}

#[test]
fn doctor_runs_the_media_tasks_in_the_deploy_branch() {
    let src = include_str!("runner.rs");
    let run_body = src
        .split("pub fn run(opts: DoctorOptions)")
        .nth(1)
        .expect("run present");
    assert!(
        run_body.contains("tasks.extend(media_doctor_tasks("),
        "doctor must add the media tasks"
    );
}
