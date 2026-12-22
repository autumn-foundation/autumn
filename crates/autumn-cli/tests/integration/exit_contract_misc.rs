//! Pins the exit codes and stderr of `autumn setup`, `sbom`, `aeo dns`,
//! `schema-org show`, `edge bundle`, `edge serve`, `edge ttfb` and
//! `i18n check` when they fail.
//!
//! These commands return their failure to one exit point in `main`. The
//! tests run the real binary in an empty directory, so they hold the code
//! and the message a user sees.

use std::path::Path;
use std::process::{Command, Output};

fn autumn_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
}

fn autumn(args: &[&str]) -> (tempfile::TempDir, Output) {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(dir.path(), args);
    (dir, output)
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

fn assert_fails(output: &Output, code: i32, needle: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(needle), "{}", describe(output));
}

#[test]
fn setup_outside_a_project_exits_1() {
    let (_dir, output) = autumn(&["setup"]);
    assert_fails(&output, 1, "Failed to read cargo metadata");
}

#[test]
fn sbom_outside_a_project_exits_1() {
    let (_dir, output) = autumn(&["sbom"]);
    assert_fails(&output, 1, "Error: cargo metadata failed: ");
}

#[test]
fn aeo_dns_without_a_base_url_exits_1() {
    let (_dir, output) = autumn(&["aeo", "dns"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "error: no base URL: pass --base-url or set [seo] base_url in autumn.toml\n",
        "{}",
        describe(&output)
    );
}

#[test]
fn aeo_dns_prints_the_zone_and_exits_0() {
    let (_dir, output) = autumn(&["aeo", "dns", "--base-url", "https://example.com"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(!output.stdout.is_empty(), "{}", describe(&output));
}

#[test]
fn schema_org_show_of_an_unknown_type_exits_1() {
    let (_dir, output) = autumn(&["schema-org", "show", "NoSuchType"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("error: `NoSuchType` is not a schema.org type this CLI knows."),
        "{}",
        describe(&output)
    );
}

#[test]
fn schema_org_show_of_a_known_type_exits_0() {
    let (_dir, output) = autumn(&["schema-org", "show", "Article"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn edge_bundle_without_a_capsule_exits_1() {
    let (_dir, output) = autumn(&["edge", "bundle"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with("  Run `autumn build` first, or give the path with --capsule.\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn i18n_check_with_a_missing_default_locale_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[i18n]\ndefault_locale = \"en\"\n",
    )
    .expect("write autumn.toml");
    let output = autumn_in(dir.path(), &["i18n", "check"]);
    assert_fails(
        &output,
        1,
        "autumn i18n check: failed to load i18n bundle: ",
    );
}

#[test]
fn i18n_check_with_nothing_to_check_exits_0() {
    let (_dir, output) = autumn(&["i18n", "check"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

/// The smallest module wasm accepts: the magic number and version 1.
const EMPTY_CAPSULE: &[u8] = b"\0asm\x01\0\0\0";

/// Runs `autumn edge serve` on an empty capsule with `args` after it.
fn edge_serve(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("c.wasm"), EMPTY_CAPSULE).expect("write capsule");
    let mut all = vec!["edge", "serve", "--capsule", "c.wasm"];
    all.extend_from_slice(args);
    autumn_in(dir.path(), &all)
}

#[test]
fn edge_serve_without_a_capsule_exits_1() {
    let (_dir, output) = autumn(&[
        "edge",
        "serve",
        "--capsule",
        "missing.wasm",
        "--origin",
        "http://127.0.0.1:1",
    ]);
    assert_fails(
        &output,
        1,
        "\u{2717} cannot read the capsule `missing.wasm`: ",
    );
}

#[test]
fn edge_serve_of_a_file_that_is_not_wasm_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("j.wasm"), "junk").expect("write junk");
    let output = autumn_in(
        dir.path(),
        &[
            "edge",
            "serve",
            "--capsule",
            "j.wasm",
            "--origin",
            "http://127.0.0.1:1",
        ],
    );
    assert_fails(&output, 1, "\u{2717} `j.wasm` is not a capsule: ");
}

#[test]
fn edge_serve_refuses_each_bad_setting_with_exit_1() {
    let origin = "http://127.0.0.1:1";
    for (args, start) in [
        (vec!["--origin", "not a url"], "\u{2717} --origin: "),
        (
            vec!["--origin", origin, "--no-probe", "--response-header", "bad"],
            "\u{2717} --response-header: ",
        ),
        (
            vec!["--origin", origin, "--no-probe", "--trusted-proxy", "nope"],
            "\u{2717} --trusted-proxy: ",
        ),
        (
            vec!["--origin", origin],
            "\u{2717} could not read the static headers from the origin: ",
        ),
        (
            vec!["--origin", origin, "--no-probe", "--kv", "missing.json"],
            "\u{2717} --kv missing.json: ",
        ),
        (
            vec!["--origin", origin, "--no-probe", "--listen", "not-an-addr"],
            "\u{2717} cannot listen on not-an-addr: ",
        ),
    ] {
        let output = edge_serve(&args);
        assert_fails(&output, 1, start);
    }
}

#[test]
fn edge_ttfb_that_cannot_reach_either_side_exits_2() {
    let (_dir, output) = autumn(&[
        "edge",
        "ttfb",
        "--edge",
        "http://127.0.0.1:1",
        "--origin",
        "http://127.0.0.1:1",
        "--path",
        "/",
        "--rounds",
        "1",
    ]);
    assert_fails(&output, 2, "\u{2717} request failed: ");
}

/// A local HTTP server that answers every request with the same `200 ok`,
/// on a background thread, for as long as the test runs.
fn same_answer_server() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("local addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut buf = [0_u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            });
        }
    });
    format!("http://{address}")
}

fn edge_ttfb_same_server(extra: &[&str]) -> Output {
    let url = same_answer_server();
    let mut args = vec![
        "edge", "ttfb", "--edge", &url, "--origin", &url, "--path", "/", "--rounds", "3",
    ];
    args.extend_from_slice(extra);
    autumn(&args).1
}

#[test]
fn edge_ttfb_with_no_divergence_passes_when_only_divergence_is_checked() {
    let output = edge_ttfb_same_server(&["--divergence-only"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("\u{2713} pass"),
        "{}",
        describe(&output)
    );
}

#[test]
fn edge_ttfb_that_misses_the_minimum_reduction_exits_1() {
    let output = edge_ttfb_same_server(&["--min-reduction", "99"]);
    assert_fails(&output, 1, "\u{2717} fail: ");
}

/// `edge serve` with a key file serves until SIGTERM, then exits 0.
#[cfg(unix)]
#[test]
fn edge_serve_with_a_kv_file_stops_cleanly_on_sigterm() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("c.wasm"), EMPTY_CAPSULE).expect("write capsule");
    std::fs::write(dir.path().join("kv.json"), r#"{"greeting": "hi"}"#).expect("write kv");
    let mut child = Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args([
            "edge",
            "serve",
            "--capsule",
            "c.wasm",
            "--origin",
            "http://127.0.0.1:1",
            "--no-probe",
            "--kv",
            "kv.json",
            "--listen",
            "127.0.0.1:0",
            "--quiet",
        ])
        .current_dir(dir.path())
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn autumn");

    // Keep the reader open to the end: the node prints again as it stops.
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let mut banner = String::new();
    stdout.read_line(&mut banner).expect("read the banner");
    assert!(banner.contains("kv: 1 key(s)"), "banner: {banner}");

    // The node installs its signal handler once it starts serving. A request
    // that the node closes shows it has, so SIGTERM drains instead of
    // killing. The empty capsule gives no answer, only the close.
    let address = banner
        .split("http://")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .expect("the banner names the address");
    let mut stream = std::net::TcpStream::connect(address).expect("connect to the node");
    std::io::Write::write_all(
        &mut stream,
        b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .expect("send a request");
    let mut answer = Vec::new();
    std::io::Read::read_to_end(&mut stream, &mut answer).expect("the node closes the request");

    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).expect("pid fits i32"));
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).expect("send SIGTERM");
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stdout, &mut rest).expect("read to the end");
    let output = child.wait_with_output().expect("wait for autumn");
    assert_eq!(output.status.code(), Some(0), "{}{rest}", describe(&output));
    assert!(
        rest.contains("Stopping: "),
        "stdout after the banner: {rest}"
    );
}
