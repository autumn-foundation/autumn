//! A serving process writes its JSON log in batches and loses no line, when it
//! is told to stop and when a handler exits it after an `ERROR`.
//!
//! Each test starts this binary again as the server, because the log goes to
//! the stdout of a process and one test ends the process. Its own binary:
//! `run()` installs process-wide state.

#![cfg(unix)]

use std::collections::BTreeSet;
use std::io::Read as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::Duration;

use autumn_web::config::{AutumnConfig, ConfigError, ConfigLoader, LogFormat};
use autumn_web::prelude::*;

const PORT: &str = "JSON_LOG_BATCHES_PORT";
const BUFFERED: &str = "JSON_LOG_BATCHES_BUFFERED";
const REQUESTS: usize = 200;

struct ServerConfig {
    port: u16,
    buffered: bool,
}

impl ConfigLoader for ServerConfig {
    async fn load(&self) -> Result<AutumnConfig, ConfigError> {
        let mut config = AutumnConfig::default();
        "127.0.0.1".clone_into(&mut config.server.host);
        config.server.port = self.port;
        config.server.prestop_grace_secs = 0;
        config.log.format = LogFormat::Json;
        config.log.buffered = self.buffered;
        Ok(config)
    }
}

#[get("/work")]
async fn work() -> &'static str {
    "done"
}

#[get("/exit")]
async fn exit() -> &'static str {
    tracing::info!("the line before");
    tracing::error!("the reason");
    std::process::exit(3);
}

/// The server process. Does nothing in a normal test run.
#[tokio::test]
async fn server() {
    let Ok(port) = std::env::var(PORT) else {
        return;
    };
    let config = ServerConfig {
        port: port.parse().expect("a port"),
        buffered: std::env::var(BUFFERED).as_deref() == Ok("true"),
    };
    let app = autumn_web::app()
        .with_config_loader(config)
        .routes(routes![work, exit]);
    Box::pin(app.run()).await;
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .expect("bind an ephemeral loopback port")
}

/// A child process that does not outlive a failed test.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        // Both fail when the process has ended, which is the usual case.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Server {
    process: Process,
    base: String,
    /// Reads the log as it comes: a full pipe would stop the server.
    log: JoinHandle<String>,
}

impl Server {
    /// Wait for the process to end. The log lines are returned without the
    /// text that the test harness prints.
    fn finish(mut self) -> (ExitStatus, Vec<serde_json::Value>) {
        let status = self.process.0.wait().expect("the server ends");
        let text = self.log.join().expect("the log reader ends");
        let lines = text
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).expect("a whole JSON line"))
            .collect();
        (status, lines)
    }
}

async fn start(buffered: bool) -> Server {
    let port = free_port();
    let child = Command::new(std::env::current_exe().expect("this binary"))
        .args(["--exact", "server", "--nocapture"])
        .env(PORT, port.to_string())
        .env(BUFFERED, buffered.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the server process");
    let mut process = Process(child);
    let mut stdout = process.0.stdout.take().expect("a piped stdout");
    let log = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).expect("UTF-8 text");
        text
    });
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..300 {
        if reqwest::get(format!("{base}/health")).await.is_ok() {
            return Server { process, base, log };
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the server never answered");
}

async fn every_request_is_logged_once(buffered: bool) {
    let server = start(buffered).await;
    let client = reqwest::Client::new();
    let mut answered = BTreeSet::new();
    for _ in 0..REQUESTS {
        let response = client.get(format!("{}/work", server.base)).send().await;
        let response = response.expect("a response");
        let id = response.headers()["x-request-id"].to_str().expect("text");
        answered.insert(id.to_owned());
    }
    let stopped = Command::new("kill")
        .args(["-TERM", &server.process.0.id().to_string()])
        .status();
    assert!(stopped.expect("run kill").success());
    let (status, lines) = server.finish();
    assert!(status.success(), "{status:?}");

    let logged: Vec<String> = lines
        .iter()
        .filter(|line| line["target"] == "autumn::access" && line["fields"]["route"] == "/work")
        .map(|line| {
            let id = &line["fields"]["request_id"];
            assert_eq!(&line["span"]["request_id"], id);
            id.as_str().expect("an id").to_owned()
        })
        .collect();
    assert_eq!(logged.len(), REQUESTS);
    assert_eq!(logged.into_iter().collect::<BTreeSet<_>>(), answered);
    let last = lines.last().expect("a line");
    assert_eq!(
        last["fields"]["message"],
        "shutdown: all phases completed cleanly"
    );
}

#[tokio::test]
async fn a_stopped_server_has_logged_every_request() {
    every_request_is_logged_once(true).await;
}

#[tokio::test]
async fn an_unbuffered_server_has_logged_every_request() {
    every_request_is_logged_once(false).await;
}

#[tokio::test]
async fn an_error_before_an_exit_is_written_with_the_lines_before_it() {
    let server = start(true).await;
    let exited = reqwest::get(format!("{}/exit", server.base)).await;
    assert!(exited.is_err());
    let (status, lines) = server.finish();
    assert_eq!(status.code(), Some(3));
    let messages: Vec<_> = lines
        .iter()
        .filter_map(|line| line["fields"]["message"].as_str())
        .collect();
    assert!(
        messages.ends_with(&["the line before", "the reason"]),
        "{messages:?}"
    );
}
