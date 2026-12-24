//! Pins the exit codes and stderr of `autumn data export` and
//! `autumn data import`.
//!
//! The commands return their failure to one exit point in `main`. The tests
//! run the real binary against a small HTTP server in the test, which plays
//! the admin CSV routes.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};

/// Serve `responses` in order, one per connection, then stop. Each entry is
/// a status line and a body. Returns the admin base URL.
fn serve(responses: Vec<(&'static str, String)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for (status, body) in responses {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream);
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line
                    .to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(str::trim)
                    .map(str::to_owned)
                {
                    length = value.parse().unwrap_or(0);
                }
            }
            let mut request_body = vec![0u8; length];
            let _ = reader.read_exact(&mut request_body);
            let mut stream = reader.into_inner();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}/admin")
}

fn autumn(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        // The server is on loopback; a proxy from the environment must not
        // stand between it and the CLI.
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy")
        .env_remove("HTTPS_PROXY")
        .env_remove("https_proxy")
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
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

fn assert_fails(output: &Output, prefix: &str) {
    assert_eq!(output.status.code(), Some(1), "{}", describe(output));
    assert!(stderr(output).starts_with(prefix), "{}", describe(output));
}

/// The import result page, with the four count cells the CLI reads.
fn result_page(inserted: u64, errors: u64) -> String {
    format!(
        "<div style=\"font-size: 1.5rem\">{inserted}</div>\
         <div style=\"font-size: 1.5rem\">0</div>\
         <div style=\"font-size: 1.5rem\">0</div>\
         <div style=\"font-size: 1.5rem\">{errors}</div>"
    )
}

fn csv(dir: &Path) -> String {
    let path = dir.join("posts.csv");
    std::fs::write(&path, "title\nhello\n").expect("write csv");
    path.to_str().expect("utf-8 path").to_owned()
}

#[test]
fn export_writes_the_csv_and_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = serve(vec![("200 OK", "title\nhello\n".to_owned())]);
    let output = autumn(dir.path(), &["data", "export", "posts", "--url", &url]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("posts.csv")).expect("csv written"),
        "title\nhello\n"
    );
}

#[test]
fn export_exits_1_on_an_http_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = serve(vec![("500 Internal Server Error", String::new())]);
    let output = autumn(dir.path(), &["data", "export", "posts", "--url", &url]);
    assert_fails(&output, "autumn data export: Server returned HTTP 500");
}

#[test]
fn import_refuses_upsert_by() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(
        dir.path(),
        &[
            "data",
            "import",
            "posts",
            "--in",
            "x.csv",
            "--upsert-by",
            "id",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "autumn data import: --upsert-by is not yet supported via the admin HTTP API; \
         omit the flag to use insert mode, or implement upsert in a custom migration script\n"
    );
}

#[test]
fn import_exits_1_when_the_file_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(
        dir.path(),
        &["data", "import", "posts", "--in", "missing.csv"],
    );
    assert_fails(
        &output,
        "autumn data import: Failed to read 'missing.csv': ",
    );
}

#[test]
fn import_exits_0_when_every_row_imports() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = csv(dir.path());
    let url = serve(vec![
        ("200 OK", "<form></form>".to_owned()),
        ("200 OK", result_page(1, 0)),
    ]);
    let output = autumn(
        dir.path(),
        &["data", "import", "posts", "--in", &input, "--url", &url],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .ends_with("inserted=1 updated=0 skipped=0 errors=0\nImport completed successfully.\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn import_exits_1_when_rows_fail() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = csv(dir.path());
    let url = serve(vec![
        ("200 OK", "<form></form>".to_owned()),
        ("200 OK", result_page(0, 2)),
    ]);
    let output = autumn(
        dir.path(),
        &["data", "import", "posts", "--in", &input, "--url", &url],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "Import completed with 2 errors. Check the admin UI for details.\n"
    );
}

#[test]
fn import_exits_1_on_an_http_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = csv(dir.path());
    let url = serve(vec![
        ("200 OK", "<form></form>".to_owned()),
        ("422 Unprocessable Entity", "bad csv".to_owned()),
    ]);
    let output = autumn(
        dir.path(),
        &["data", "import", "posts", "--in", &input, "--url", &url],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "autumn data import: Server returned HTTP 422 Unprocessable Entity:\nbad csv\n"
    );
}
