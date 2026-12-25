//! Pins the exit codes and stderr of `autumn webhook sim` and `autumn test`.
//!
//! Each command returns its result to one exit point in `main`. The tests
//! drive the real binary, so they hold the code and the message a user sees,
//! whatever path the result takes inside the CLI.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::thread;

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

fn describe(output: &Output) -> String {
    format!(
        "exit={:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        stdout(output),
        stderr(output),
    )
}

fn assert_exit(output: &Output, code: i32, needle: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(needle), "{}", describe(output));
}

// ── autumn webhook sim ───────────────────────────────────────────────

/// Run `autumn webhook sim <provider> <url>` with `payload`.
fn sim(provider: &str, url: &str, payload: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command.args([
        "webhook",
        "sim",
        provider,
        url,
        "--secret",
        "secret",
        "--payload",
        payload,
    ]);
    // A proxy in the environment would answer for the loopback server.
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        command.env_remove(var);
    }
    command
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1");
    command.output().expect("run autumn webhook sim")
}

/// Run `autumn webhook sim` against a loopback server that answers one
/// request with `status_line` and `body`.
fn sim_against(provider: &str, payload: &str, status_line: &str, body: &str) -> Output {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind webhook server");
    let addr = listener.local_addr().expect("server addr");
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept webhook");
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        loop {
            let read = stream.read(&mut buffer).expect("read webhook request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request).into_owned();
            if let Some((headers, sent)) = text.split_once("\r\n\r\n") {
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                if sent.len() >= length {
                    break;
                }
            }
        }
        stream
            .write_all(response.as_bytes())
            .expect("write webhook response");
    });
    let output = sim(provider, &format!("http://{addr}/webhook"), payload);
    server.join().expect("webhook server finishes");
    output
}

#[test]
fn webhook_sim_refuses_an_unknown_provider_with_exit_1() {
    let output = sim("carrier-pigeon", "http://127.0.0.1:9/webhook", "{}");
    assert_exit(&output, 1, "Error: ");
    assert!(stdout(&output).is_empty(), "{}", describe(&output));
}

#[test]
fn webhook_sim_exits_0_on_a_success_status() {
    let output = sim_against("github", r#"{"ok":true}"#, "200 OK", "thanks");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let out = stdout(&output);
    assert!(
        out.contains("✅ Response Status: 200 OK\n"),
        "{}",
        describe(&output)
    );
    assert!(
        out.contains("📝 Response Body: thanks\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn webhook_sim_gives_a_fresh_body_id_and_exits_1_on_a_conflict() {
    let output = sim_against(
        "stripe",
        r#"{"id":"evt_1","type":"charge.succeeded"}"#,
        "409 Conflict",
        "duplicate",
    );
    assert_exit(
        &output,
        1,
        "❌ Webhook endpoint returned status: 409 Conflict\n",
    );
    let err = stderr(&output);
    assert!(
        err.contains("409 is replay protection"),
        "{}",
        describe(&output)
    );
    assert!(
        err.ends_with("Response Body: duplicate\n"),
        "{}",
        describe(&output)
    );
    assert!(
        stdout(&output).contains("🔁 Fresh delivery ID: id = sim-stripe-"),
        "{}",
        describe(&output)
    );
}

#[test]
fn webhook_sim_exits_1_when_the_endpoint_is_not_listening() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let output = sim(
        "generic",
        &format!("http://127.0.0.1:{port}/webhook"),
        r#"{"ok":true}"#,
    );
    assert_exit(&output, 1, "❌ Failed to send webhook: ");
}

// ── autumn test ──────────────────────────────────────────────────────

/// Run `autumn test` in `dir` with only `database_url` naming a database.
fn autumn_test(dir: &Path, args: &[&str], database_url: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command.arg("test").args(args).current_dir(dir);
    for var in [
        "DATABASE_URL",
        "AUTUMN_DATABASE__URL",
        "AUTUMN_DATABASE__PRIMARY_URL",
        "AUTUMN_ENV",
        "AUTUMN_PROFILE",
    ] {
        command.env_remove(var);
    }
    if let Some(url) = database_url {
        command.env("DATABASE_URL", url);
    }
    command.output().expect("run autumn test")
}

#[test]
fn autumn_test_exits_1_with_no_database_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_test(dir.path(), &[], None);
    assert_exit(
        &output,
        1,
        "\u{2717} No test database URL found.\n  Set database.primary_url (or database.url) in \
         autumn.toml (optionally under [profile.test.database]), or set \
         AUTUMN_DATABASE__PRIMARY_URL / AUTUMN_DATABASE__URL / DATABASE_URL.\n",
    );
}

#[test]
fn autumn_test_exits_1_when_the_url_names_no_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_test(dir.path(), &[], Some("postgres://127.0.0.1:1"));
    assert_exit(
        &output,
        1,
        "\u{2717} The resolved test database URL does not name a database (nothing to make \
         test-safe).\n",
    );
}

#[test]
fn autumn_test_exits_1_and_names_the_step_that_failed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_test(dir.path(), &["--reset"], Some("postgres://127.0.0.1:1/app"));
    assert_exit(&output, 1, "  Test database: \"app_test\"\n");
    assert!(
        stderr(&output).ends_with("\u{2717} `autumn db drop --force` failed (exit 1).\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn autumn_test_without_reset_names_the_create_step() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_test(dir.path(), &[], Some("postgres://127.0.0.1:1/app_test"));
    assert_exit(&output, 1, "  Test database: \"app_test\"\n");
    let err = stderr(&output);
    assert!(!err.contains("db drop"), "{}", describe(&output));
    assert!(
        err.ends_with("\u{2717} `autumn db create` failed (exit 1).\n"),
        "{}",
        describe(&output)
    );
}
