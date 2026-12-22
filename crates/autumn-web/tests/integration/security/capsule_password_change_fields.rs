//! Plaintext passwords from the generated account forms in a failure capsule.
//!
//! **Attacker:** anyone who can read a failure capsule: an operator, a
//! contractor handed one to replay a bug, a backup of the capsule directory,
//! a capsule attached to an issue. They hold no account in the app.
//! **Defender:** an app built with `autumn generate auth`, with
//! `[failure_capture] enabled = true` and the default `[log]
//! filter_parameters`. The failure-capsules guide says form fields that match
//! the filter are masked, and the filter's built-in list covers `password`
//! and `password_confirmation`.
//! **Flag:** a user's current or new password, in the clear, in a capsule
//! file.
//!
//! The generated change-password form posts `current_password`,
//! `new_password` and `new_password_confirmation`, and the change-email form
//! posts `current_password`. Names are matched exactly after normalization,
//! so none of the three is `password`: any 5xx on those routes (a pool
//! timeout, a lost connection) writes both passwords to disk verbatim. The
//! database holds only a digest, so the capsule is the one place the
//! plaintext lands.
//!
//! The framework writes those names itself, so its built-in list must cover
//! them, the same way it covers the `password` and `password_confirmation`
//! of the generated sign-up and reset forms.

use std::path::{Path, PathBuf};
use std::time::Duration;

use autumn_web::config::AutumnConfig;
use autumn_web::prelude::*;
use autumn_web::reexports::axum::Form;
use autumn_web::test::TestApp;

const CURRENT: &str = "current-password-sentinel-capsule";
const NEW: &str = "new-password-sentinel-capsule";

/// The fields of the generated `POST /account/password` form.
#[derive(serde::Deserialize)]
#[allow(dead_code, reason = "the fields are read only by the extractor")]
struct ChangePasswordForm {
    current_password: String,
    new_password: String,
    new_password_confirmation: String,
}

/// The fields of the generated `POST /account/email` form.
#[derive(serde::Deserialize)]
#[allow(dead_code, reason = "the fields are read only by the extractor")]
struct ChangeEmailForm {
    new_email: String,
    current_password: String,
}

/// The generated handler after it read the form, when the database is
/// unreachable: the update fails with a 500.
#[post("/account/password")]
async fn change_password(Form(_form): Form<ChangePasswordForm>) -> AutumnResult<&'static str> {
    Err(AutumnError::internal_server_error_msg(
        "could not update the password: connection lost",
    ))
}

#[post("/account/email")]
async fn change_email(Form(_form): Form<ChangeEmailForm>) -> AutumnResult<&'static str> {
    Err(AutumnError::internal_server_error_msg(
        "could not update the email: connection lost",
    ))
}

fn capture_config(dir: &Path) -> AutumnConfig {
    let mut config = AutumnConfig {
        profile: Some("test".into()),
        ..AutumnConfig::default()
    };
    config.security.csrf.enabled = false;
    config.failure_capture.enabled = true;
    config.failure_capture.dir = dir.to_string_lossy().into_owned();
    config
}

/// The capsule files in `dir`, once `expected` of them are written. Capsules
/// are written on a detached task, so this polls for up to 10 s.
async fn await_capsules(dir: &Path, expected: usize) -> Vec<PathBuf> {
    let list = || -> Vec<PathBuf> {
        std::fs::read_dir(dir).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                    .collect()
            },
        )
    };
    for _ in 0..500 {
        let paths = list();
        if paths.len() >= expected {
            return paths;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    list()
}

#[tokio::test]
async fn a_change_password_failure_does_not_write_either_password_to_disk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client = TestApp::new()
        .config(capture_config(dir.path()))
        .routes(routes![change_password])
        .build();

    client
        .post("/account/password")
        .form(&format!(
            "current_password={CURRENT}&new_password={NEW}&new_password_confirmation={NEW}"
        ))
        .send()
        .await
        .assert_status(500);

    let paths = await_capsules(dir.path(), 1).await;
    assert_eq!(paths.len(), 1, "the 500 writes one capsule");
    let capsule = std::fs::read_to_string(&paths[0]).expect("capsule readable");
    assert!(
        !capsule.contains(CURRENT),
        "the current password reached the capsule in the clear: {capsule}"
    );
    assert!(
        !capsule.contains(NEW),
        "the new password reached the capsule in the clear: {capsule}"
    );
}

#[tokio::test]
async fn a_change_email_failure_does_not_write_the_password_to_disk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client = TestApp::new()
        .config(capture_config(dir.path()))
        .routes(routes![change_email])
        .build();

    client
        .post("/account/email")
        .form(&format!(
            "new_email=ada%40example.com&current_password={CURRENT}"
        ))
        .send()
        .await
        .assert_status(500);

    let paths = await_capsules(dir.path(), 1).await;
    assert_eq!(paths.len(), 1, "the 500 writes one capsule");
    let capsule = std::fs::read_to_string(&paths[0]).expect("capsule readable");
    assert!(
        !capsule.contains(CURRENT),
        "the current password reached the capsule in the clear: {capsule}"
    );
    assert!(
        capsule.contains("ada%40example.com"),
        "the other fields are still recorded: {capsule}"
    );
}
