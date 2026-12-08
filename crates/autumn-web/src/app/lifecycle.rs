//! Replica lag monitoring, readiness signals and shutdown hooks.

#[cfg(feature = "db")]
use crate::state::AppState;

use super::ShutdownHook;

/// Interval between replica lag checks: half the limit, from 250ms to 5s.
#[cfg(feature = "db")]
pub(super) fn replica_lag_check_interval(max_lag: std::time::Duration) -> std::time::Duration {
    (max_lag / 2).clamp(
        std::time::Duration::from_millis(250),
        std::time::Duration::from_secs(5),
    )
}

/// Measure the replica lag once and record it. One step of the monitor.
#[cfg(feature = "db")]
pub(super) async fn sample_replica_lag(
    replica: &diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>,
    probes: &crate::probe::ProbeState,
    max_lag: std::time::Duration,
    budget: std::time::Duration,
) {
    match replica.get().await {
        Ok(conn) => {
            crate::probe::refresh_replica_lag_bounded(probes, conn, budget, |conn| {
                Box::pin(crate::db::measure_replica_lag(conn, max_lag))
            })
            .await;
        }
        // A full pool is not a stale replica. Keep the last sample: it ages
        // out on its own (see `ProbeState::replica_status`).
        Err(error) => tracing::debug!(
            target: "autumn::db",
            error = %crate::db_url::redact_targets_in_message(&error.to_string()),
            "replica lag check skipped: no replica connection"
        ),
    }
}

#[cfg(all(feature = "db", feature = "test-support"))]
impl AppState {
    /// Take one replica lag sample, as the background monitor does. For
    /// tests that do not run the monitor. Does nothing without a replica
    /// pool or `database.replica_max_lag_ms`.
    #[doc(hidden)]
    pub async fn sample_replica_lag_for_test(&self) {
        let (Some(replica), Some(max_lag)) = (self.replica_pool(), self.probes().replica_max_lag())
        else {
            return;
        };
        let budget = crate::probe::replica_lag_query_budget(max_lag);
        sample_replica_lag(replica, self.probes(), max_lag, budget).await;
    }
}

/// Measure the replica lag until `shutdown`. `None` when there is no replica
/// or no `database.replica_max_lag_ms`.
#[cfg(feature = "db")]
pub(super) fn spawn_replica_lag_monitor(
    state: &AppState,
    shutdown: tokio_util::sync::CancellationToken,
) -> Option<tokio::task::JoinHandle<()>> {
    let replica = state.replica_pool()?.clone();
    let max_lag = state.probes().replica_max_lag()?;
    let probes = state.probes().clone();
    let interval = replica_lag_check_interval(max_lag);
    // A query that hangs (for example on a half-open TCP connection) must not
    // keep the monitor from its next sample.
    let budget = crate::probe::replica_lag_query_budget(max_lag);
    Some(tokio::spawn(async move {
        loop {
            sample_replica_lag(&replica, &probes, max_lag, budget).await;
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = shutdown.cancelled() => break,
            }
        }
    }))
}

/// Stamp a loopback peer (`127.0.0.1`) on Unix-domain-socket requests.
///
/// A UDS connection has no TCP peer `SocketAddr`, so without this the
/// trusted-proxy resolver and the [`ClientAddr`](crate::extract::ClientAddr)
/// extractor resolve no client address — breaking any route or middleware that
/// requires `ClientAddr` and any IP-based maintenance/rate-limit behavior. Local
/// daemon requests are loopback-equivalent, so present them as a `127.0.0.1`
/// connection (matching how an equivalent localhost TCP request is treated).
/// Installed before `TrustedProxiesLayer` on the UDS serve path only.
#[cfg(unix)]
pub(super) async fn stamp_loopback_connect_info(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_none()
    {
        let loopback =
            std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0);
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(loopback));
    }
    next.run(req).await
}

/// Signal `autumn serve --daemon`'s supervisor that startup is complete.
///
/// The CLI passes a path via `AUTUMN_SERVE_READY_FILE` and polls for it; we
/// create it here, immediately after [`mark_startup_complete`], so the
/// supervisor's notion of "ready" means the socket is bound and serving *and*
/// startup hooks/migrations have finished — with no dependence on the app's HTTP
/// middleware (the startup barrier, maintenance mode, rate limiting, or custom
/// health paths, which an HTTP readiness probe would all have to thread).
///
/// Line one is the app's *resolved* graceful-drain budget in seconds
/// (`prestop_grace_secs + shutdown_timeout_secs`). The supervisor records this so
/// `autumn serve stop` waits for the budget the app will actually drain for —
/// even when a custom `with_config_loader` set it — instead of reconstructing it
/// from TOML/env and risking a premature `SIGKILL`.
///
/// Line two is where the app *actually* bound, as `<transport> <address>`. The
/// supervisor cannot derive this: `server.port = 0` resolves in the kernel, a
/// socket adopted from a predecessor keeps that process's port, and a custom
/// `with_config_loader` can put the app anywhere. Reporting it is what lets
/// `autumn serve --daemon` write an address-discovery file on Windows, where
/// there is no Unix socket path to hand the app in advance.
///
/// Best-effort: a write failure only delays readiness detection until the
/// supervisor's timeout, and a non-daemon run leaves the variable unset (no-op).
///
/// [`mark_startup_complete`]: crate::probe::ProbeState::mark_startup_complete
pub(super) fn signal_serve_ready(drain_budget_secs: u64, bound_endpoint: &str) {
    let Some(path) = std::env::var_os("AUTUMN_SERVE_READY_FILE") else {
        return;
    };
    if path.is_empty() {
        return;
    }
    let path = std::path::PathBuf::from(path);
    // Write a temp sibling and rename it into place: the supervisor polls for the path and then
    // reads it, so the file must appear with its full contents.
    let mut tmp = path.clone();
    tmp.as_mut_os_string().push(".tmp");
    if let Err(e) = std::fs::write(&tmp, serve_ready_payload(drain_budget_secs, bound_endpoint))
        .and_then(|()| std::fs::rename(&tmp, &path))
    {
        let _ = std::fs::remove_file(&tmp);
        tracing::warn!(error = %e, path = %path.display(),
            "could not write serve readiness file");
    }
}

/// Turn a bound address into one a client can actually dial.
///
/// A wildcard bind is a *bind*, never a dial address — the same rule
/// `[cluster] advertise_addr` already enforces, for the same reason: handing a
/// peer `0.0.0.0` gives it something nothing can reach, and the failure then
/// looks like a network fault rather than the address it is. The production
/// smart default binds `0.0.0.0`, so without this a `--release` daemon publishes
/// an undialable `serve.addr` while reporting a successful start.
///
/// Only the *host* is rewritten, to loopback of the matching family; the
/// resolved port is what the supervisor could not have known and is preserved
/// exactly. An address that is already specific passes through untouched, and so
/// does one that will not parse — better to publish what we bound than to invent
/// something.
pub(super) fn dialable_endpoint(addr: &str) -> String {
    let Ok(parsed) = addr.parse::<std::net::SocketAddr>() else {
        return addr.to_owned();
    };
    if !parsed.ip().is_unspecified() {
        return addr.to_owned();
    }
    match parsed {
        std::net::SocketAddr::V4(_) => format!("127.0.0.1:{}", parsed.port()),
        std::net::SocketAddr::V6(_) => format!("[::1]:{}", parsed.port()),
    }
}

/// The readiness file's contents: the drain budget, then the bound endpoint.
///
/// Two lines rather than one structured value so the first line stays exactly
/// what it has always been — a bare integer — and the endpoint is additive. The
/// endpoint is `<transport> <address>` split on the FIRST space only, so a Unix
/// socket path containing spaces survives the round trip. An empty endpoint
/// emits no second line at all, rather than a blank one a reader could mistake
/// for an address. The last line, `capability shutdown-signal`, shows that the
/// app watches the shutdown-signal file; see
/// [`serve_ready_advertises_shutdown_signal`].
///
/// Public because it *is* the wire format between the app and its supervisor:
/// `autumn-cli`'s `parse_ready_payload` round-trips against this exact function,
/// so the two cannot drift into disagreement the way two hand-written parsers
/// would.
#[must_use]
pub fn serve_ready_payload(drain_budget_secs: u64, bound_endpoint: &str) -> String {
    let endpoint = bound_endpoint.trim();
    if endpoint.is_empty() {
        return format!("{drain_budget_secs}\n{SHUTDOWN_SIGNAL_CAPABILITY_LINE}");
    }
    format!("{drain_budget_secs}\n{endpoint}\n{SHUTDOWN_SIGNAL_CAPABILITY_LINE}")
}

/// The ready-file line that says this app watches `AUTUMN_SHUTDOWN_SIGNAL_FILE`.
///
/// Written only after the watcher is armed. A supervisor that finds a ready file
/// without it and without an endpoint line knows the app predates the signal
/// file (#2458). An older supervisor reads `capability` as an unknown transport
/// and ignores the line. Only `autumn dev` on non-Unix reads it; elsewhere the
/// line is harmless.
pub(super) const SHUTDOWN_SIGNAL_CAPABILITY_LINE: &str = "capability shutdown-signal";

/// Whether a ready file says the app drains when asked through the signal file.
#[must_use]
pub fn serve_ready_advertises_shutdown_signal(payload: &str) -> bool {
    payload
        .lines()
        .any(|line| line.trim() == SHUTDOWN_SIGNAL_CAPABILITY_LINE)
}

/// Prepare a Unix-socket path for binding: remove a *stale* socket left by a
/// previous run, but refuse to touch a non-socket file (guards against
/// clobbering a regular file) or a socket with a **live** listener (probed via
/// `connect`; clobbering it would silently make that service unreachable —
/// instead we fail like a TCP `EADDRINUSE`). A missing path is fine.
///
/// # Errors
///
/// Returns an error if the path exists and is not a socket, names a live
/// listener, or the stale socket cannot be removed.
#[cfg(unix)]
pub(super) fn prepare_unix_socket_path(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::FileTypeExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            match std::os::unix::net::UnixStream::connect(path) {
                Ok(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    format!(
                        "refusing to bind unix socket: {} is already in use by a \
                         live listener",
                        path.display()
                    ),
                )),
                // No listener (`ECONNREFUSED`) or the path vanished: the socket is stale.
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                    ) =>
                {
                    std::fs::remove_file(path)
                }
                // `EACCES`/`EPERM` or anything else: the socket may be a live listener whose
                // permissions deny us, so refuse rather than clobber it.
                Err(e) => Err(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    format!(
                        "refusing to bind unix socket: cannot determine whether {} \
                         is live ({e}); not removing it",
                        path.display()
                    ),
                )),
            }
        }
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "refusing to bind unix socket: {} exists and is not a socket",
                path.display()
            ),
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// What the fleet's final flush may spend of the shutdown budget. The larger
/// of the injected-clock and real elapsed times counts: the flush bounds
/// blocking I/O, so a fixed or unadvanced injected clock (which reads zero
/// while a real drain runs) must not hand it a fresh full budget, and a
/// simulated clock that ran ahead of real time still spends its virtual time.
#[cfg(feature = "sqlite")]
pub(super) fn fleet_flush_budget(
    shutdown_budget: std::time::Duration,
    injected_elapsed: std::time::Duration,
    real_elapsed: std::time::Duration,
) -> std::time::Duration {
    shutdown_budget.saturating_sub(injected_elapsed.max(real_elapsed))
}

/// How long to wait for the cluster's departure notice, given how much of the
/// shutdown budget the request drain already spent.
///
/// The departure itself is bounded by `LEAVE_BUDGET` inside the node; this
/// clamps the *wait* to what is left of `shutdown_timeout_secs`, so the leave
/// notice is a slice of the shutdown budget rather than an extension of it.
/// Without the clamp a drain that ran to its deadline would still be followed
/// by a full `LEAVE_BUDGET` sleep, and a supervisor timing the process out at
/// `shutdown_timeout_secs` could `SIGKILL` it mid-hook.
///
/// Returns zero when the drain has already consumed the budget: the departure
/// is skipped and the peer converges on the suspicion timeout, which is the
/// documented contract for a shutdown that overran.
#[cfg(feature = "cluster")]
pub(super) fn cluster_departure_wait(
    shutdown_budget: std::time::Duration,
    drain_elapsed: std::time::Duration,
) -> std::time::Duration {
    crate::cluster::LEAVE_BUDGET.min(shutdown_budget.saturating_sub(drain_elapsed))
}

pub(super) async fn run_shutdown_hooks(hooks: &[ShutdownHook]) {
    for hook in hooks.iter().rev() {
        hook().await;
    }
}

/// Run shutdown hooks in reverse-registration order (LIFO), enforcing a
/// per-hook timeout and a hard total-budget ceiling.
///
/// Plugin ordering rule: plugins register hooks during `build()`, which is
/// called before any app `on_shutdown` calls, so app hooks run **before**
/// plugin hooks (LIFO means last-registered runs first).
///
/// Overruns are logged at WARN but do not block the remaining budget.
pub(super) async fn run_shutdown_hooks_with_timeout(
    hooks: &[ShutdownHook],
    per_hook_budget: std::time::Duration,
    total_budget: std::time::Duration,
) {
    let deadline = tokio::time::Instant::now() + total_budget;
    for hook in hooks.iter().rev() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            tracing::warn!("shutdown: total hook budget exhausted; skipping remaining hooks");
            break;
        }
        let timeout = remaining.min(per_hook_budget);
        // An overrun is non-fatal; only exhausting the drain deadline exits with status 1.
        if tokio::time::timeout(timeout, hook()).await.is_err() {
            tracing::warn!(
                per_hook_budget_ms = timeout.as_millis(),
                "shutdown: hook overran per-hook timeout; continuing with remaining budget"
            );
        }
    }
}
