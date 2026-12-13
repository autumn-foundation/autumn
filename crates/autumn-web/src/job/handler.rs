//! Trace context propagation and handler execution.

use std::sync::Arc;

use futures::FutureExt as _;
use serde_json::Value;

use crate::job_tracking::PendingSettle;
use crate::{AppState, AutumnError, AutumnResult};

use super::JobHandler;
use super::execution::{
    BoundedRun, ExecutionBounds, JobExecutionOutcome, bound_run, job_timeout_message,
};

// ── W3C Trace Context helpers ────────────────────────────────────────────────
//
// The inject/extract helpers use a plain `HashMap` carrier, so no HTTP crate is needed.

/// Trace context to persist on a durable job row.
///
/// `(None, None)` unless OTLP telemetry is compiled in, so a durable backend
/// needs no `cfg` of its own around the two columns.
#[cfg(feature = "sqlite")]
#[cfg_attr(
    not(feature = "telemetry-otlp"),
    allow(
        clippy::missing_const_for_fn,
        reason = "the OTLP arm is not const; only the no-op arm could be"
    )
)]
pub(super) fn capture_job_trace_context_for_backend() -> (Option<String>, Option<String>) {
    #[cfg(feature = "telemetry-otlp")]
    {
        capture_job_trace_context()
    }
    #[cfg(not(feature = "telemetry-otlp"))]
    {
        (None, None)
    }
}

/// Re-parent `span` on the trace context a durable row carried.
///
/// A no-op unless OTLP telemetry is compiled in.
#[cfg(feature = "sqlite")]
#[cfg_attr(
    not(feature = "telemetry-otlp"),
    allow(
        clippy::missing_const_for_fn,
        reason = "the OTLP arm is not const; only the no-op arm could be"
    )
)]
pub(super) fn restore_job_trace_context_for_backend(
    span: &tracing::Span,
    traceparent: Option<&str>,
    tracestate: Option<&str>,
) {
    #[cfg(feature = "telemetry-otlp")]
    if let Some(cx) = restore_job_trace_context(traceparent, tracestate) {
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        let _ = span.set_parent(cx);
    }
    #[cfg(not(feature = "telemetry-otlp"))]
    {
        let _ = (span, traceparent, tracestate);
    }
}

/// Serialize the current active span's W3C trace context into portable
/// strings `(traceparent, tracestate)`.  Returns `(None, None)` when no
/// global propagator is installed or no active span exists.
#[cfg(feature = "telemetry-otlp")]
pub(super) fn capture_job_trace_context() -> (Option<String>, Option<String>) {
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;

    let cx = tracing::Span::current().context();
    let mut map = std::collections::HashMap::<String, String>::new();
    opentelemetry::global::get_text_map_propagator(|propagator| {
        propagator.inject_context(&cx, &mut JobMapInjector(&mut map));
    });
    (map.remove("traceparent"), map.remove("tracestate"))
}

/// Reconstruct an OpenTelemetry [`Context`](opentelemetry::Context) from
/// serialized W3C `traceparent` / `tracestate` strings captured at enqueue
/// time.  Returns `None` when the `traceparent` is absent or unparseable so
/// the caller can fall back to a fresh root span instead of propagating a
/// broken context.
#[cfg(feature = "telemetry-otlp")]
pub(super) fn restore_job_trace_context(
    traceparent: Option<&str>,
    tracestate: Option<&str>,
) -> Option<opentelemetry::Context> {
    use opentelemetry::trace::TraceContextExt as _;

    let tp = traceparent?;
    let mut map = std::collections::HashMap::<String, String>::new();
    map.insert("traceparent".to_owned(), tp.to_owned());
    if let Some(ts) = tracestate {
        map.insert("tracestate".to_owned(), ts.to_owned());
    }
    let cx = opentelemetry::global::get_text_map_propagator(|propagator| {
        propagator.extract(&JobMapExtractor(&map))
    });
    if cx.span().span_context().is_valid() {
        Some(cx)
    } else {
        None
    }
}

#[cfg(feature = "telemetry-otlp")]
pub(super) struct JobMapExtractor<'a>(pub(super) &'a std::collections::HashMap<String, String>);

#[cfg(feature = "telemetry-otlp")]
impl opentelemetry::propagation::Extractor for JobMapExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }
}

#[cfg(feature = "telemetry-otlp")]
pub(super) struct JobMapInjector<'a>(pub(super) &'a mut std::collections::HashMap<String, String>);

#[cfg(feature = "telemetry-otlp")]
impl opentelemetry::propagation::Injector for JobMapInjector<'_> {
    fn set(&mut self, key: &str, value: String) {
        self.0.insert(key.to_owned(), value);
    }
}

pub(super) fn build_job_consumer_span(name: &str, attempt: u32) -> tracing::Span {
    tracing::info_span!("job.execute", "otel.kind" = "consumer", job.name = %name, job.attempt = attempt)
}

/// Run one job attempt. Settle its tracked record at once.
///
/// Use this for a queue with no claim, such as the in-process queue.
/// A claimed queue uses [`run_claimed_job_handler`] and settles after its ack.
pub(super) async fn run_job_handler(
    name: &str,
    handler: JobHandler,
    state: AppState,
    payload: Value,
    final_attempt: bool,
    bounds: ExecutionBounds,
    run: crate::cost::WorkRun,
) -> JobExecutionOutcome {
    let (outcome, pending) =
        run_claimed_job_handler(name, handler, state, payload, final_attempt, bounds, run).await;
    pending.apply(name).await;
    outcome
}

/// Run one job attempt, metered as one job run (issue #1720). All job
/// backends run their handlers through here.
///
/// This function does not settle the tracked record. The caller applies the
/// returned [`PendingSettle`] after the queue ack succeeds (issue #2583).
/// A rejected ack means another attempt owns the job.
pub(super) async fn run_claimed_job_handler(
    name: &str,
    handler: JobHandler,
    state: AppState,
    payload: Value,
    final_attempt: bool,
    bounds: ExecutionBounds,
    run: crate::cost::WorkRun,
) -> (JobExecutionOutcome, PendingSettle) {
    use crate::cost::WrapMetered as _;
    crate::cost::WorkMeter::start(&state, crate::cost::WorkKind::Job, name, run)
        .wrap(run_job_handler_unmetered(
            name,
            handler,
            state,
            payload,
            final_attempt,
            bounds,
        ))
        .await
}

/// Why a tracked job's capsule is not replayable.
#[cfg(feature = "reporting")]
pub(super) const TRACKED_JOB_CAPSULE_NOTE: &str = "the job was tracked; replay runs a job untracked, so a \
     handler that reads its job context would take a path production did not take";

/// The capture settings and filter a job capsule uses, built once per app
/// (#2351 item 6).
#[cfg(feature = "reporting")]
pub(super) struct JobCaptureContext {
    /// The configuration these were built from. A different one rebuilds them.
    config: Arc<crate::config::AutumnConfig>,
    settings: Arc<crate::capsule::CaptureSettings>,
    filter: Arc<crate::log::filter::ParameterFilter>,
}

/// The app's [`JobCaptureContext`], when failure capture is on.
#[cfg(feature = "reporting")]
pub(super) fn job_capture_context(state: &AppState) -> Option<Arc<JobCaptureContext>> {
    let config = state.extension::<crate::config::AutumnConfig>()?;
    if !config.failure_capture.enabled {
        return None;
    }
    if let Some(context) = state.extension::<JobCaptureContext>()
        && Arc::ptr_eq(&context.config, &config)
    {
        return Some(context);
    }
    // Same composition as the request capture layer, so one `[log] filter_parameters`
    // list governs job and request capsules alike.
    let mut filter_parameters = config.log.filter_parameters.clone();
    filter_parameters.extend(crate::encryption::registered_encrypted_column_names());
    filter_parameters.extend(crate::confidential::registered_confidential_column_names());
    state.insert_extension(JobCaptureContext {
        settings: Arc::new(crate::capsule::settings_from_config(&config)),
        filter: Arc::new(crate::log::filter::ParameterFilter::new(
            &filter_parameters,
            &config.log.unfilter_parameters,
        )),
        config,
    });
    state.extension::<JobCaptureContext>()
}

pub(super) async fn run_job_handler_unmetered(
    name: &str,
    handler: JobHandler,
    state: AppState,
    payload: Value,
    final_attempt: bool,
    bounds: ExecutionBounds,
) -> (JobExecutionOutcome, PendingSettle) {
    // A failing job gets a capsule like a failing request (#1634); the scope wraps the
    // whole execution so every seam records against it. The tracked envelope is stripped
    // first so the capsule records the args the handler sees, not the envelope and its
    // hashed polling token.
    let (tracked_key, payload) = crate::job_tracking::take_tracked_payload(payload);

    #[cfg(feature = "reporting")]
    if let Some(context) = job_capture_context(&state) {
        let payload_for_capsule = payload.clone();
        let tracked = tracked_key.is_some();
        let state_cache = state.has_cache();
        // Boxed, so the capture branch does not add a second copy of the run
        // to this future.
        let run = Box::pin(run_job_handler_inner(
            name,
            handler,
            state,
            tracked_key,
            payload,
            final_attempt,
            bounds,
        ));
        return crate::capsule::capture::capture_job(
            name,
            &payload_for_capsule,
            Arc::clone(&context.settings),
            Arc::clone(&context.filter),
            async move {
                // Capture strips the tracking envelope, and replay runs the
                // handler untracked. A tracked handler can branch on
                // `is_tracked()` or report progress, so its capsule says it
                // cannot replay (#2351).
                if let Some(scope) = crate::capsule::current_scope() {
                    scope.note_state_cache(state_cache);
                    if tracked {
                        scope.note(TRACKED_JOB_CAPSULE_NOTE);
                        scope.mark_truncated();
                    }
                }
                run.await
            },
            |(outcome, _)| job_capsule_outcome(outcome, final_attempt),
        )
        .await;
    }
    run_job_handler_inner(
        name,
        handler,
        state,
        tracked_key,
        payload,
        final_attempt,
        bounds,
    )
    .await
}

/// The capsule outcome a finished job execution records, or `None` when there
/// is nothing to capture — it succeeded, or it failed on an attempt that will
/// be retried.
///
/// Every attempt is *captured*; only some are *persisted*. Capturing costs a
/// task-local scope and a buffer the attempt drops on the way out, while
/// persisting costs the worker an awaited directory-scan-and-write, so a job
/// with `max_attempts = 25` that keeps failing must not leave 25 near-identical
/// capsules and evict every other capsule in the directory on the way.
///
/// A **panic** is the exception, and it is why capture cannot be gated on
/// `final_attempt` the way persistence is: all three backends dead-letter a
/// panicked job immediately, whatever attempts remain, so its first attempt is
/// also its last — and gating capture would mean the one job failure most
/// worth a capsule never produced one.
#[cfg(feature = "reporting")]
pub(super) fn job_capsule_outcome(
    outcome: &JobExecutionOutcome,
    final_attempt: bool,
) -> Option<crate::capsule::CapsuleOutcome> {
    match outcome {
        JobExecutionOutcome::Succeeded | JobExecutionOutcome::LeaseLost => None,
        JobExecutionOutcome::Failed(_) if !final_attempt => None,
        JobExecutionOutcome::Failed(message) => Some(crate::capsule::CapsuleOutcome::Status {
            // A job has no HTTP status; 500 is what the same failure produces through a
            // request, and what capsule readers and replay comparison expect.
            code: 500,
            message: message.clone(),
            problem_type: None,
        }),
        JobExecutionOutcome::Panicked(payload) => Some(crate::capsule::CapsuleOutcome::Panic {
            status: 500,
            payload: payload.clone(),
            backtrace: None,
        }),
    }
}

pub(super) async fn run_job_handler_inner(
    name: &str,
    handler: JobHandler,
    state: AppState,
    tracked_key: Option<String>,
    mut payload: Value,
    final_attempt: bool,
    bounds: ExecutionBounds,
) -> (JobExecutionOutcome, PendingSettle) {
    // A job run is work a sim drain must see (issue #2967).
    crate::sim::note_drain_progress();
    // Every backend runs handlers through here. The `JobContext` is made ambient for
    // the run so `ctx.set_progress` works from anywhere inside the handler.
    let tracked = tracked_key.as_ref().and_then(|key| {
        crate::job_tracking::tracking_store_from_state(&state).map(|store| (store, key.clone()))
    });
    let ctx = tracked
        .as_ref()
        .map_or_else(crate::job_tracking::JobContext::none, |(store, key)| {
            crate::job_tracking::JobContext::tracked(key.clone(), store.clone())
        });
    let signals = crate::job_tracking::RunSignals::default();
    let ctx = ctx.with_run(signals.clone());

    // The free `events::publish` inside a job dispatches to this app, not the
    // process-global bus.
    let event_app = state.clone();
    #[cfg(feature = "db")]
    let tx_timeout_state = state.clone();
    let interceptor = state
        .extension::<Arc<dyn crate::interceptor::JobInterceptor>>()
        .map(|arc| (*arc).clone());

    // Only the interceptor reads `payload` once the handler has it, so
    // without one the handler takes it rather than a deep copy.
    let payload_for_handler = if interceptor.is_some() {
        payload.clone()
    } else {
        std::mem::take(&mut payload)
    };
    let next = Box::pin(async move {
        let future_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (handler)(state, payload_for_handler)
        }));

        let future = match future_res {
            Ok(f) => f,
            Err(panic) => {
                std::panic::resume_unwind(panic);
            }
        };

        future.await
    });

    let interceptor_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(interceptor) = &interceptor {
            interceptor.intercept_execute(name, &payload, next)
        } else {
            next
        }
    }));

    let outcome = match interceptor_res {
        Ok(future) => {
            let execution = std::panic::AssertUnwindSafe(future).catch_unwind();
            // A job runs outside any request, so its framework transactions
            // get the configured timeouts from here (#3057).
            #[cfg(feature = "db")]
            let execution = crate::db::scope_background_tx_timeouts(&tx_timeout_state, execution);
            let scoped = crate::job_tracking::scope(
                ctx.clone(),
                crate::events::scope_event_app(event_app, execution),
            );
            // Inside the bound, so a stalled store counts toward the job timeout.
            let scoped = async move {
                if let Some((store, key)) = tracked {
                    let _ = store.mark_running(&key).await;
                }
                scoped.await
            };
            match bound_run(scoped, &bounds, &signals).await {
                BoundedRun::Finished(Ok(Ok(()))) => JobExecutionOutcome::Succeeded,
                // `message`, not `Display`: this string is persisted in a
                // failure capsule and compared byte for byte on replay, so
                // it must not move when `Display` gains the field list.
                BoundedRun::Finished(Ok(Err(error))) => {
                    JobExecutionOutcome::Failed(error.message())
                }
                BoundedRun::Finished(Err(panic)) => {
                    JobExecutionOutcome::Panicked(format_job_panic(panic.as_ref()))
                }
                BoundedRun::TimedOut(limit) => {
                    JobExecutionOutcome::Failed(job_timeout_message(limit))
                }
                BoundedRun::LeaseLost => JobExecutionOutcome::LeaseLost,
            }
        }
        Err(panic) => JobExecutionOutcome::Panicked(format_job_panic(panic.as_ref())),
    };

    let pending = if tracked_key.is_none() {
        PendingSettle::None
    } else {
        match &outcome {
            JobExecutionOutcome::Succeeded => PendingSettle::Success(ctx),
            // Every backend dead-letters a panic whatever attempts remain.
            JobExecutionOutcome::Panicked(_) => PendingSettle::Failure(ctx),
            JobExecutionOutcome::Failed(_) if final_attempt => PendingSettle::Failure(ctx),
            // A retry is pending, or another worker owns the job now. Leave
            // the record running so progress persists across attempts.
            JobExecutionOutcome::Failed(_) | JobExecutionOutcome::LeaseLost => PendingSettle::None,
        }
    };

    (outcome, pending)
}

pub fn format_job_panic(panic: &(dyn std::any::Any + Send)) -> String {
    let detail = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&'static str>().copied())
        .unwrap_or("non-string panic payload");
    format!("job handler panicked: {detail}")
}

pub(super) fn format_enqueue_panic(panic: &(dyn std::any::Any + Send)) -> AutumnError {
    let detail = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&'static str>().copied())
        .unwrap_or("non-string panic payload");
    AutumnError::internal_server_error(std::io::Error::other(format!(
        "job enqueue panicked: {detail}"
    )))
}

pub(super) async fn run_enqueue_interceptor(
    interceptor: Arc<dyn crate::interceptor::JobInterceptor>,
    name: &str,
    payload: &Value,
    actual_enqueue: std::pin::Pin<
        Box<dyn std::future::Future<Output = AutumnResult<()>> + Send + '_>,
    >,
) -> AutumnResult<()> {
    let setup_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        interceptor.intercept_enqueue(name, payload, actual_enqueue)
    }));
    let fut = match setup_res {
        Ok(f) => f,
        Err(panic) => return Err(format_enqueue_panic(panic.as_ref())),
    };
    match std::panic::AssertUnwindSafe(fut).catch_unwind().await {
        Ok(res) => res,
        Err(panic) => Err(format_enqueue_panic(panic.as_ref())),
    }
}
