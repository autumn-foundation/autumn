//! The canary rollback flag drains the canary cohort only (issue #4064).
//!
//! Stable and canary replicas can share a working directory, so both see the
//! same flag file. Each test starts real replicas: this binary runs itself
//! again with [`REPLICA_ENV`] set, and [`replica_process`] serves an app.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use autumn_web::canary::{
    CANARY_ENV, CANARY_ROLLBACK_FLAG_FILE, CanaryState, DEPLOY_VERSION_ENV, RollbackSignal,
};

/// Set on a child process, so that [`replica_process`] serves an app.
const REPLICA_ENV: &str = "AUTUMN_TEST_CANARY_REPLICA";

/// Longer than a debug boot on a loaded CI runner.
const DEADLINE: Duration = Duration::from_mins(1);

#[autumn_web::get("/")]
async fn index() -> &'static str {
    "ok"
}

/// The body of a replica. With no [`REPLICA_ENV`] it is an ordinary test run,
/// and there is nothing to do.
#[tokio::test(flavor = "multi_thread")]
async fn replica_process() {
    if std::env::var_os(REPLICA_ENV).is_none() {
        return;
    }
    let app = autumn_web::app().routes(autumn_web::routes![index]);
    Box::pin(app.run()).await;
}

struct Replica {
    child: Child,
    addr: SocketAddr,
}

impl Replica {
    fn start(dir: &Path, env: &[(&str, &str)]) -> Self {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .expect("reserve a port")
            .port();
        let test_name = concat!(module_path!(), "::replica_process");
        let test_name = test_name.split_once("::").expect("a module path").1;
        let child = Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", test_name])
            .current_dir(dir)
            .env_remove(CANARY_ENV)
            .env_remove(DEPLOY_VERSION_ENV)
            .env(REPLICA_ENV, "1")
            .env("AUTUMN_SERVER__HOST", "127.0.0.1")
            .env("AUTUMN_SERVER__PORT", port.to_string())
            .env("AUTUMN_SERVER__PRESTOP_GRACE_SECS", "0")
            .envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start a replica");
        Self {
            child,
            addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        }
    }

    fn is_ready(&self) -> bool {
        let Ok(mut stream) = TcpStream::connect(self.addr) else {
            return false;
        };
        let request = b"GET /ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let mut response = String::new();
        stream.write_all(request).is_ok()
            && stream.read_to_string(&mut response).is_ok()
            && response.starts_with("HTTP/1.1 200")
    }

    fn wait_until_ready(&mut self) {
        let start = Instant::now();
        while !self.is_ready() {
            let exited = self.child.try_wait().expect("poll the replica");
            assert_eq!(exited, None, "the replica exited before it was ready");
            assert!(start.elapsed() < DEADLINE, "the replica never became ready");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_for_exit(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("poll the replica") {
                return status;
            }
            assert!(start.elapsed() < DEADLINE, "the replica never drained");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The replica polls the flag every 500 ms, so watch it for three polls.
    fn assert_keeps_serving(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            assert!(self.is_ready(), "the replica stopped serving");
            std::thread::sleep(Duration::from_millis(100));
        }
        let exited = self.child.try_wait().expect("poll the replica");
        assert_eq!(exited, None, "the replica exited");
    }
}

impl Drop for Replica {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_flag(dir: &Path) {
    CanaryState::write_rollback_flag(
        &dir.join(CANARY_ROLLBACK_FLAG_FILE),
        &RollbackSignal::default(),
    )
    .expect("write the rollback flag");
}

#[test]
fn a_rollback_drains_the_canary_and_not_the_stable_replica_beside_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut stable = Replica::start(dir.path(), &[]);
    let mut canary = Replica::start(dir.path(), &[(CANARY_ENV, "true")]);
    // `AUTUMN_CANARY` puts a replica in the cohort under any version label.
    let mut labelled = Replica::start(
        dir.path(),
        &[(CANARY_ENV, "true"), (DEPLOY_VERSION_ENV, "v2")],
    );
    stable.wait_until_ready();
    canary.wait_until_ready();
    labelled.wait_until_ready();

    write_flag(dir.path());

    assert!(canary.wait_for_exit().success());
    assert!(labelled.wait_for_exit().success());
    stable.assert_keeps_serving();
}

#[test]
fn a_flag_present_at_boot_drains_only_the_canary() {
    let dir = tempfile::tempdir().expect("temp dir");
    write_flag(dir.path());
    let mut stable = Replica::start(dir.path(), &[]);
    let mut canary = Replica::start(dir.path(), &[(CANARY_ENV, "true")]);

    assert!(canary.wait_for_exit().success());
    stable.wait_until_ready();
    stable.assert_keeps_serving();
}
