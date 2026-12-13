#![allow(
    unused_imports,
    reason = "these imports stand in for the `use super::*` glob of one file; a feature set that compiles a test out leaves its import unused"
)]

#[cfg(feature = "acme")]
use super::listeners::install_custom_domain_retention_pruner;

use super::prepare_unix_socket_path;

#[test]
fn prepare_unix_socket_path_noop_when_absent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("missing.sock");
    prepare_unix_socket_path(&path).expect("absent path is fine");
    assert!(!path.exists());
}

#[test]
fn prepare_unix_socket_path_removes_stale_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("stale.sock");
    // Bind then drop a real socket to leave a stale socket file behind.
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind socket");
    drop(listener);
    assert!(path.exists(), "socket file should exist before prepare");
    prepare_unix_socket_path(&path).expect("stale socket should be removed");
    assert!(!path.exists(), "stale socket should be unlinked");
}

#[test]
fn prepare_unix_socket_path_refuses_live_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("live.sock");
    // Keep the listener bound so a connect probe succeeds.
    let _listener = std::os::unix::net::UnixListener::bind(&path).expect("bind socket");
    let err = prepare_unix_socket_path(&path).expect_err("must refuse a live socket");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    assert!(path.exists(), "live socket must not be removed");
}

#[test]
fn prepare_unix_socket_path_errors_on_regular_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("not-a-socket");
    std::fs::write(&path, b"i am a regular file").expect("write file");
    let err = prepare_unix_socket_path(&path).expect_err("must refuse a non-socket file");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(path.exists(), "regular file must not be removed");
}

/// Regression (#2652): the one-shot `autumn db retention` path must
/// install the same `dyn CustomDomainPruner` the server installs — the
/// TLS bind path that used to do it never runs in a one-shot, so the
/// `custom_domains` retention dataset always reported "custom domains
/// are not enabled".
#[cfg(feature = "acme")]
#[tokio::test]
async fn retention_mode_installs_the_custom_domain_pruner() {
    fn acme_with_custom_domains(enabled: bool) -> crate::config::AcmeConfig {
        let toml = format!(
            "domains = [\"app.example.com\"]\ncontact_email = \"ops@example.com\"\n\
                 [custom_domains]\nenabled = {enabled}\n"
        );
        toml::from_str(&toml).expect("test ACME config parses")
    }

    // Custom domains enabled: the pruner is installed without an ACME issuer. Pruning
    // touches only the registry and the certificate store, so no CA is contacted.
    let state = crate::state::AppState::for_test();
    super::install_custom_domain_retention_pruner(
        Some(&acme_with_custom_domains(true)),
        None,
        &state,
        true,
    )
    .await;
    assert!(
        state
            .extension::<std::sync::Arc<dyn crate::custom_domain::CustomDomainPruner>>()
            .is_some(),
        "one-shot retention must install the custom-domain pruner"
    );

    // Custom domains disabled: nothing is installed, and the dataset keeps
    // its honest "not enabled" report.
    let state = crate::state::AppState::for_test();
    super::install_custom_domain_retention_pruner(
        Some(&acme_with_custom_domains(false)),
        None,
        &state,
        true,
    )
    .await;
    assert!(
        state
            .extension::<std::sync::Arc<dyn crate::custom_domain::CustomDomainPruner>>()
            .is_none()
    );

    // No ACME at all: nothing is installed.
    let state = crate::state::AppState::for_test();
    super::install_custom_domain_retention_pruner(None, None, &state, true).await;
    assert!(
        state
            .extension::<std::sync::Arc<dyn crate::custom_domain::CustomDomainPruner>>()
            .is_none()
    );
}
