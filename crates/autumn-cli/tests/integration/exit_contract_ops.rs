//! Pins the exit codes and stderr of `autumn maintenance`, `canary`,
//! `export`, `credentials show` and `alert test` when they fail.
//!
//! These commands return their failure to one exit point in `main`. The
//! tests run the real binary in an empty directory, so they hold the code
//! and the message a user sees.

use std::path::Path;
use std::process::{Command, Output};

fn autumn_in(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command
        .args(args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .env_remove("AUTUMN_MASTER_KEY")
        .env_remove("AUTUMN_MAINTENANCE_FLAG_FILE")
        .stdin(std::process::Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("run autumn")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

fn describe(output: &Output) -> String {
    format!(
        "exit={:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        stderr(output),
    )
}

fn assert_fails(output: &Output, code: i32, prefix: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(prefix), "{}", describe(output));
}

/// A directory where each flag file is a directory, so every platform
/// refuses to write, read or remove it as a file.
fn blocked_flag_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for flag in ["autumn-maintenance.json", "autumn-canary-rollback.json"] {
        std::fs::create_dir_all(dir.path().join("tmp").join(flag)).expect("mkdir the blocker");
    }
    dir
}

#[test]
fn maintenance_and_canary_exit_1_when_the_flag_file_cannot_be_reached() {
    let dir = blocked_flag_dir();
    for (args, prefix) in [
        (
            &["maintenance", "on"][..],
            "\u{274C} Failed to write maintenance flag: ",
        ),
        (
            &["maintenance", "off"],
            "\u{274C} Failed to remove maintenance flag: ",
        ),
        (
            &["canary", "rollback"],
            "\u{274C} Failed to write canary rollback flag: ",
        ),
        (
            &["canary", "promote"],
            "\u{274C} Failed to clear canary rollback flag: ",
        ),
        (
            &["canary", "status"],
            "\u{274C} Failed to read canary rollback flag: ",
        ),
    ] {
        let output = autumn_in(dir.path(), args, &[]);
        assert_fails(&output, 1, prefix);
    }
}

#[test]
fn maintenance_and_canary_succeed_with_a_writable_flag_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    for args in [
        &["maintenance", "on"][..],
        &["maintenance", "off"],
        &["canary", "rollback"],
        &["canary", "status"],
        &["canary", "promote"],
    ] {
        let output = autumn_in(dir.path(), args, &[]);
        assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    }
}

#[test]
fn export_from_an_unreachable_app_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(
        dir.path(),
        &[
            "export",
            "--url",
            "http://127.0.0.1:1",
            "--output",
            "x.json",
        ],
        &[],
    );
    assert_fails(
        &output,
        1,
        "Failed to fetch health from http://127.0.0.1:1: Request failed: ",
    );
    assert!(!dir.path().join("x.json").exists());
}

#[test]
fn credentials_show_without_a_master_key_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    let credentials = dir.path().join("config/credentials");
    std::fs::create_dir_all(&credentials).expect("mkdir");
    std::fs::write(credentials.join("development.toml.enc"), "not a cipher")
        .expect("write credentials");
    let output = autumn_in(dir.path(), &["credentials", "show"], &[]);
    assert_fails(&output, 1, "autumn credentials show: no master key found");
}

#[test]
fn credentials_show_with_no_file_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(dir.path(), &["credentials", "show"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn alert_test_with_a_broken_config_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "bad = [").expect("write autumn.toml");
    let output = autumn_in(dir.path(), &["alert", "test"], &[]);
    assert_fails(&output, 1, "Error: failed to load configuration: ");
}

#[test]
fn alert_test_of_a_channel_that_is_not_configured_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(dir.path(), &["alert", "test", "--channel", "slack"], &[]);
    assert_fails(
        &output,
        1,
        "Error: no configured alert channel named 'slack'. ",
    );
}

#[test]
fn alert_test_that_cannot_deliver_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(
        dir.path(),
        &["alert", "test"],
        &[
            ("AUTUMN_ALERTS__WEBHOOK_URL", "http://127.0.0.1:1/hook"),
            ("AUTUMN_ALERTS__WEBHOOK_SECRET", "test-secret"),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("\u{274c} webhook: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn alert_test_with_no_channel_configured_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(dir.path(), &["alert", "test"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("No outbound alert delivery channels are configured."),
        "{}",
        describe(&output)
    );
}

/// A local HTTP server that answers each request with `200 OK`, on a
/// background thread, for as long as the test runs.
fn accepting_server() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("local addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut buf = [0_u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            });
        }
    });
    format!("http://{address}")
}

#[test]
fn alert_test_that_delivers_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("{}/hook", accepting_server());
    let output = autumn_in(
        dir.path(),
        &["alert", "test"],
        &[
            ("AUTUMN_ALERTS__WEBHOOK_URL", &url),
            ("AUTUMN_ALERTS__WEBHOOK_SECRET", "test-secret"),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("webhook: delivered"),
        "{}",
        describe(&output)
    );
}
