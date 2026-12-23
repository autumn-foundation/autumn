//! Shutdown signals, in-place upgrade and canary rollback.

#[cfg(all(feature = "upgrade", unix))]
use crate::state::AppState;

#[cfg(feature = "upgrade")]
/// Serve in-place upgrades for the lifetime of the process (issue #1674).
///
/// Each `SIGUSR2` attempts one handover. A failed attempt is logged and the
/// current build carries on serving — including its live state, which is
/// unfrozen again — so a later signal (with a fixed binary) can retry.
#[cfg(unix)]
pub(super) async fn watch_for_in_place_upgrade(
    config: &crate::config::UpgradeConfig,
    signal: Option<tokio::signal::unix::Signal>,
    socket: Option<crate::upgrade::HandoffSocket>,
    state: AppState,
    cutover: tokio_util::sync::CancellationToken,
) {
    // Registered at the top of `run()` so the signal is never fatal; `None`
    // means the handler could not be installed at all, which was reported then.
    let Some(mut signal) = signal else {
        return;
    };
    // Clamped: a zero-second budget would abandon every successor before it
    // could possibly have finished booting.
    let ready_timeout = std::time::Duration::from_secs(config.ready_timeout_secs.max(1));

    while signal.recv().await.is_some() {
        if !config.enabled {
            tracing::warn!(
                "SIGUSR2 received but in-place upgrade is disabled \
                 ([server.upgrade] enabled = false); ignoring"
            );
            continue;
        }
        // Refused, not attempted: besides the second postmaster, this process's drain would stop
        // the cluster under the successor.
        #[cfg(feature = "managed-pg")]
        if crate::managed_pg::is_supervising() {
            let error = crate::upgrade::UpgradeError::Unsupported(
                "it supervises a managed Postgres cluster, which cannot be handed over with \
                 the socket — the successor would start a second postmaster over the same \
                 data directory",
            );
            tracing::error!(error = %error, "in-place upgrade refused");
            continue;
        }
        let Some(socket) = socket.as_ref() else {
            let error = crate::upgrade::UpgradeError::UnsupportedListener(
                "the server is not bound to a plain TCP listener",
            );
            tracing::error!(error = %error, "in-place upgrade refused");
            continue;
        };
        tracing::info!("SIGUSR2 received, starting an in-place upgrade");
        let plan = crate::upgrade::UpgradePlan {
            socket,
            registry: state.extension::<crate::upgrade::LiveStateRegistry>(),
            ready_timeout,
            clock: state.clock_arc(),
            entropy: state.entropy_arc(),
        };
        match crate::upgrade::upgrade_in_place(plan).await {
            Ok(handover) => {
                tracing::info!(
                    successor_pid = handover.successor_pid,
                    generation = handover.generation,
                    elapsed_ms = u64::try_from(handover.elapsed.as_millis()).unwrap_or(u64::MAX),
                    "in-place upgrade complete: the successor is serving on this socket, \
                     draining this build"
                );
                cutover.cancel();
                return;
            }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "in-place upgrade abandoned; this build is still serving and its live \
                     state is writable again"
                );
            }
        }
    }
}

pub(super) enum DrainCause {
    /// `SIGTERM`/Ctrl-C, or a canary rollback flag: the process is going away
    /// and its address goes with it.
    Signal,
    /// An in-place upgrade (#1674): a successor is already accepting on this
    /// process's listening socket, so the address stays up throughout.
    UpgradeCutover,
}

/// Environment variable naming a file whose appearance drains this app.
///
/// Windows has no `SIGTERM`, so a parent process that supervises an Autumn app
/// (today: `autumn dev`) could only stop it with `TerminateProcess` — which
/// skips `on_shutdown` hooks entirely, orphaning a managed Postgres child on
/// every hot reload (issue #1616). Setting this variable gives such a parent a
/// portable way to request the *same* graceful drain a signal triggers: create
/// the file, and the app runs its normal shutdown sequence.
///
/// Opt-in: unset (or empty), nothing watches anything. The file's contents are
/// never read — its existence is the whole signal — so a parent can create it
/// with a plain zero-byte `File::create`. It must be a regular file; a directory
/// at that path is ignored.
///
/// **Honored on non-Unix targets only.** On Unix `SIGTERM` already does this
/// job, and arming a file-triggered drain there would put a production
/// deployment one operator-configured path away from being drainable by anything
/// that can create a file. The variable is accepted and ignored on Unix.
pub const SHUTDOWN_SIGNAL_FILE_ENV: &str = "AUTUMN_SHUTDOWN_SIGNAL_FILE";

/// Resolve the cooperative-shutdown file from a raw environment value.
///
/// Split out from the env read so it is testable without mutating process-global
/// state. A blank value is treated as unset: an exported-but-empty variable must
/// not resolve to the current directory, where an unrelated file would drain the
/// app.
#[cfg_attr(
    unix,
    allow(
        dead_code,
        reason = "the non-Unix drain arm, compiled and tested on every platform"
    )
)]
pub(super) fn external_shutdown_path_from(
    value: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    let trimmed = value?.to_string_lossy().trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    // Build from the trimmed value: stray whitespace would name a path the parent never writes,
    // and every reload would silently stall for the full budget.
    Some(std::path::PathBuf::from(trimmed))
}

/// Resolve when the cooperative-shutdown file at `path` exists.
///
/// Never resolves when `path` is `None` (the feature is not configured), so an
/// app that does not opt in is unaffected. Resolves immediately when the file is
/// already present at boot: a supervising parent removes a stale file before
/// spawning, so a file that survives into a fresh process means a stop was
/// requested and unhandled — draining is the safe direction.
#[cfg_attr(
    unix,
    allow(
        dead_code,
        reason = "the non-Unix drain arm, compiled and tested on every platform"
    )
)]
pub(super) async fn external_shutdown_signal(path: Option<std::path::PathBuf>) {
    let Some(path) = path else {
        std::future::pending::<()>().await;
        return;
    };
    let interval = std::time::Duration::from_millis(100);
    loop {
        // `is_file`, not "exists": a variable pointed at a directory would drain every boot and
        // exit 0, which a supervisor reads as a healthy restart loop.
        if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
            return;
        }
        tokio::time::sleep(interval).await;
    }
}

/// Wait for a shutdown signal (Ctrl+C, SIGTERM on Unix, or a canary rollback
/// flag file written by a controller).
///
/// Returns the reason the drain began. Also resolves on an in-place
/// upgrade cutover (#1674), whose drain skips the readiness flip and the
/// prestop grace because the address never goes away.
///
/// Returns when any signal is received. Axum's `with_graceful_shutdown`
/// then stops accepting new connections and drains in-flight requests.
///
/// The canary rollback arm lets a progressive-delivery controller drain and
/// retire a bad canary replica without sending `SIGTERM` by hand: it writes
/// [`crate::canary::CANARY_ROLLBACK_FLAG_FILE`] and Autumn runs the identical
/// graceful-shutdown sequence (ready → 503, prestop grace, drain, clean exit).
/// A replica outside the canary cohort ignores that file.
pub(super) async fn shutdown_signal(
    upgrade_cutover: tokio_util::sync::CancellationToken,
    canary: crate::canary::CanaryState,
) -> DrainCause {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("Failed to install Ctrl+C handler");
        tracing::info!("Received Ctrl+C, starting graceful shutdown");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("Failed to install SIGTERM handler")
            .recv()
            .await;
        tracing::info!("Received SIGTERM, starting graceful shutdown");
    };

    // Windows has no `SIGTERM`; console control events mean the same thing (#1639).
    // `CTRL_C` and `CTRL_BREAK` do not terminate the process, so the drain completes.
    // `CTRL_CLOSE`, `CTRL_LOGOFF` and `CTRL_SHUTDOWN` bound only the handler routine, which tokio
    // returns from at once, so the drain races termination. Supervisors should stop the app with
    // `autumn serve stop` or the Service Control Manager, which wait for the recorded budget.
    #[cfg(windows)]
    let terminate = async {
        use tokio::signal::windows;
        let mut close = windows::ctrl_close().expect("Failed to install CTRL_CLOSE handler");
        let mut logoff = windows::ctrl_logoff().expect("Failed to install CTRL_LOGOFF handler");
        let mut shutdown =
            windows::ctrl_shutdown().expect("Failed to install CTRL_SHUTDOWN handler");
        let mut brk = windows::ctrl_break().expect("Failed to install CTRL_BREAK handler");
        let event = tokio::select! {
            _ = close.recv() => "CTRL_CLOSE",
            _ = logoff.recv() => "CTRL_LOGOFF",
            _ = shutdown.recv() => "CTRL_SHUTDOWN",
            _ = brk.recv() => "CTRL_BREAK",
        };
        tracing::info!(
            event,
            "Received a console control event, starting graceful shutdown"
        );
    };

    #[cfg(not(any(unix, windows)))]
    let terminate = std::future::pending::<()>();

    let canary_rollback = async {
        canary_rollback_signal(
            &canary,
            std::path::Path::new(crate::canary::CANARY_ROLLBACK_FLAG_FILE),
        )
        .await;
        tracing::info!("Canary rollback signalled, starting graceful shutdown");
    };

    // A parent with no `SIGTERM` to send (`autumn dev` on Windows) requests the drain by creating
    // a file (#1616). Not armed on Unix, where it would be an unauthenticated drain trigger for
    // anything able to create the path, and `SIGTERM` already exists.
    #[cfg(not(unix))]
    let external_stop = async {
        let path =
            external_shutdown_path_from(std::env::var_os(SHUTDOWN_SIGNAL_FILE_ENV).as_deref());
        external_shutdown_signal(path.clone()).await;
        tracing::warn!(
            path = ?path,
            "Cooperative shutdown requested via {SHUTDOWN_SIGNAL_FILE_ENV}, starting graceful shutdown"
        );
    };

    #[cfg(unix)]
    let external_stop = std::future::pending::<()>();

    let upgrade = async {
        upgrade_cutover.cancelled().await;
        tracing::info!("Successor is serving after an in-place upgrade, draining this build");
    };

    tokio::select! {
        () = ctrl_c => DrainCause::Signal,
        () = terminate => DrainCause::Signal,
        () = canary_rollback => DrainCause::Signal,
        () = external_stop => DrainCause::Signal,
        () = upgrade => DrainCause::UpgradeCutover,
    }
}

/// Resolve when the canary rollback flag file is present at `path`.
///
/// Never resolves outside the canary cohort: a stable replica can run in the
/// same directory as the canary, and must keep serving when it is retired.
///
/// A rollback signal is intentionally **sticky across restarts**: if the flag is
/// already present at boot (e.g. a supervisor restarted the process after a
/// rollback), this resolves immediately so the replica drains and exits again
/// rather than rejoining the canary cohort. The replica keeps draining until a
/// controller clears the signal with `autumn canary promote` (or scales the
/// replica to zero). At startup the framework also flips `/ready` to draining
/// when the flag is present, so a restarted rolled-back replica never serves
/// canary traffic.
///
/// Uses async stat so the 500 ms poll never blocks the executor thread.
pub(super) async fn canary_rollback_signal(
    canary: &crate::canary::CanaryState,
    path: &std::path::Path,
) {
    if !canary.is_canary() {
        return std::future::pending().await;
    }
    let interval = std::time::Duration::from_millis(500);
    loop {
        if tokio::fs::metadata(path).await.is_ok() {
            return;
        }
        tokio::time::sleep(interval).await;
    }
}
