//! The failure-capsule seam for enqueues and after-commit jobs (#1634).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

#[cfg(any(test, feature = "reporting"))]
use crate::time::SignedDuration;
use crate::time::Timestamp;
use crate::{AppState, AutumnError, AutumnResult};

use super::JobHandler;

// ── Failure-capsule seam (#1634) ─────────────────────────────────────────────
//
// `capsule` is behind the `reporting` feature, so each helper here has a no-op twin and
// the seam stays one line at each enqueue entry point whatever the feature set.

/// Answer an enqueue from the capsule's effect tape, when one is serving this
/// task.
///
/// Returns `Some(result)` when a replay handled the enqueue — the job is
/// *asserted* against the recording and **never written to a queue** — and
/// `None` when there is no tape and the caller should enqueue normally.
///
/// This sits ahead of the job-client lookup in every free enqueue function
/// rather than inside [`JobClient`], because a replay never starts a job
/// runtime: there is no client to route through, and the "job runtime is not
/// initialized" error a replayed handler would otherwise get is a failure the
/// recording never produced.
#[cfg(feature = "reporting")]
pub(super) fn replayed_enqueue(
    name: &str,
    payload: &Value,
    schedule: EnqueueSchedule,
) -> Option<AutumnResult<()>> {
    use crate::capsule::effects::EnqueueVerdict;

    let tape = crate::capsule::effects::current_tape()?;
    Some(
        match tape.next_job(name, &capsule_job_payload(payload), schedule) {
            EnqueueVerdict::Queued => Ok(()),
            // A recorded backend rejection is reproduced. The message goes back verbatim:
            // a handler that propagates it puts it in the outcome, which replay compares
            // exactly, so a prefix would turn an unchanged capsule into a mismatch. The
            // status goes back too, so a handler branching on it takes the same path; an
            // older capsule has none and gets 500.
            EnqueueVerdict::Failed(error, status) => Err(rebuilt_enqueue_error(error, status)),
            // `next_job` already logged the divergence. Fail closed rather than report
            // success against a queue that was never touched.
            EnqueueVerdict::Diverged => Err(AutumnError::internal_server_error(
                std::io::Error::other(format!(
                    "the replayed run enqueued '{name}', which the capsule has no recording \
                     for; nothing was written to a queue"
                )),
            )),
        },
    )
}

/// Note that this run enqueued a job inside the caller's transaction, and mark
/// the capsule incomplete.
///
/// A transactional enqueue is two recorded effects for one action: the
/// [`JobEffect`](crate::capsule::JobEffect) this seam records, and the job-row
/// INSERT the database tape records on the attributed connection. Replay
/// serves the first and cannot issue the second — the free enqueue functions
/// answer from the tape before any client is reached, and replay starts no job
/// runtime to rebuild the statement (or the entropy draw that mints the job
/// id) with. Leaving that mismatch in place would report an unchanged request
/// as `diverged`, which is exactly the false signal the tape audit exists to
/// avoid, so the capsule declares itself incomplete instead.
#[cfg(all(feature = "reporting", feature = "db"))]
pub(super) fn note_transactional_enqueue() {
    if let Some(scope) = crate::capsule::current_scope() {
        scope.note(TRANSACTIONAL_ENQUEUE_NOTE);
        scope.mark_truncated();
    }
}

/// No capsule support compiled in: nothing to note.
#[cfg(all(not(feature = "reporting"), feature = "db"))]
pub(super) const fn note_transactional_enqueue() {}

/// Why a capsule from a run that used `enqueue_on_conn` is not replayable.
#[cfg(all(feature = "reporting", feature = "db"))]
pub(super) const TRANSACTIONAL_ENQUEUE_NOTE: &str = "the run enqueued a job inside its own transaction (`enqueue_on_conn`), which the capsule \
     records both as an enqueue and as the job-row INSERT on the database tape; replay can \
     serve the first but never issue the second, so the recording is not replayable";

/// Run one job handler with the application's `JobInterceptor` applied, if it
/// registered one.
///
/// The interceptor is part of how a job *executes*: an application can use it
/// to reject, wrap, time or short-circuit a run, so a capsule recorded with one
/// installed describes an execution that went through it. Replay dispatches a
/// recorded job directly rather than through a worker, and so needs this to
/// take the same path — otherwise a capsule whose failure came from the
/// interceptor replays without it and reports a mismatch against code nobody
/// changed.
///
/// The interceptor is read from the state's extensions, which is the same place
/// [`run_job_handler_inner`] reads it, so the two cannot disagree about which
/// interceptor is in force.
pub async fn run_handler_with_interceptor(
    name: &str,
    handler: JobHandler,
    state: AppState,
    payload: Value,
) -> AutumnResult<()> {
    let interceptor = state
        .extension::<Arc<dyn crate::interceptor::JobInterceptor>>()
        .map(|arc| (*arc).clone());
    let payload_for_handler = payload.clone();
    // The contexts of a production run (#2351): the replayed app for events, the
    // background transaction timeouts, and an untracked, never-cancelled job context.
    // Replay refuses a tracked job's capsule, so untracked is what production saw.
    let event_app = state.clone();
    #[cfg(feature = "db")]
    let tx_timeout_state = state.clone();
    let next = Box::pin(async move { (handler)(state, payload_for_handler).await });
    let execution = async move {
        match interceptor {
            Some(interceptor) => interceptor.intercept_execute(name, &payload, next).await,
            None => next.await,
        }
    };
    #[cfg(feature = "db")]
    let execution = crate::db::scope_background_tx_timeouts(&tx_timeout_state, execution);
    let ctx = crate::job_tracking::JobContext::none()
        .with_run(crate::job_tracking::RunSignals::default());
    crate::job_tracking::scope(ctx, crate::events::scope_event_app(event_app, execution)).await
}

/// Run an after-commit registration on the enqueue seam.
///
/// The deferred callback runs from `tokio::task::spawn`, which does not inherit
/// task-locals, so the capture scope is gone by the time the enqueue actually
/// reaches a backend. So the seam is the registration: replay answers here,
/// and capture records here.
///
/// The tape position is taken before the registration runs. It is filled with
/// the result after, error included (#2351 item 9). A registration can fail,
/// for example with no job runtime. If capture recorded a success, replay
/// would return `Ok(())` to a handler that got an error. With no open
/// transaction, the registration enqueues at once on this task. Capture does
/// not record that inner enqueue a second time.
pub(super) async fn after_commit_seam(
    name: &str,
    payload: &Value,
    schedule: EnqueueSchedule,
    // Boxed: the registration holds a whole enqueue, and the seam must not
    // copy it into each caller's future.
    register: Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + '_>>,
) -> AutumnResult<()> {
    if let Some(answer) = replayed_enqueue(name, payload, schedule) {
        return answer;
    }
    let slot = reserve_enqueue(payload);
    let result = without_enqueue_tee(register).await;
    fill_after_commit_enqueue(slot, name, schedule, result.as_ref().err());
    result
}

/// The error a replay gives for a recorded enqueue failure: its message,
/// with its status when the capsule has one.
#[cfg(feature = "reporting")]
pub(super) fn rebuilt_enqueue_error(message: String, status: Option<u16>) -> AutumnError {
    let error = AutumnError::internal_server_error(std::io::Error::other(message));
    match status.and_then(|status| http::StatusCode::from_u16(status).ok()) {
        Some(status) => error.with_status(status),
        None => error,
    }
}

/// Mark the capsule incomplete when replay cannot rebuild a failed
/// enqueue's error: field details or a problem type the tape does not keep
/// change its public `code()`.
#[cfg(feature = "reporting")]
pub(super) fn note_unrebuildable_enqueue_error(
    scope: &crate::capsule::CaptureScope,
    error: &AutumnError,
) {
    let rebuilt = rebuilt_enqueue_error(error.message(), Some(error.status().as_u16()));
    // `details()` too: an empty field map has the plain error's code, but
    // the rebuilt error has no details at all.
    if rebuilt.code() != error.code() || error.details().is_some() {
        scope.note(
            "an enqueue failed with an error that replay cannot rebuild (field details or a \
             problem type); the capsule is not replayable",
        );
        scope.mark_truncated();
    }
}

/// Complete an after-commit slot with the registration's result.
#[cfg(feature = "reporting")]
pub(super) fn fill_after_commit_enqueue(
    slot: Option<EnqueueSlot>,
    name: &str,
    schedule: EnqueueSchedule,
    error: Option<&AutumnError>,
) {
    let Some(slot) = slot else {
        return;
    };
    if let Some(error) = error {
        note_unrebuildable_enqueue_error(&slot.scope, error);
    }
    let (delay_secs, due_at) = match schedule {
        EnqueueSchedule::Immediate => (None, None),
        EnqueueSchedule::After(delay) => (Some(delay_seconds(delay)), None),
        EnqueueSchedule::At(deadline) => (None, Some(deadline)),
    };
    slot.scope.fill_job_enqueue(
        slot.index,
        crate::capsule::JobEffect {
            name: name.to_owned(),
            payload: capsule_job_payload(&slot.payload),
            delay_secs,
            due_at,
            requested_due_at: None,
            // `message`, not `Display`: recorded on the capsule tape.
            error: error.map(AutumnError::message),
            error_status: error.map(|error| error.status().as_u16()),
        },
    );
}

/// No capsule support compiled in: nothing to record.
#[cfg(not(feature = "reporting"))]
pub(super) const fn fill_after_commit_enqueue(
    _slot: Option<EnqueueSlot>,
    _name: &str,
    _schedule: EnqueueSchedule,
    _error: Option<&AutumnError>,
) {
}

tokio::task_local! {
    /// Set while an outer seam owns this enqueue's tape slot.
    static ENQUEUE_TEE_SUPPRESSED: ();
}

/// Run `future` with the inner enqueue seam silent: the caller records it.
pub(super) async fn without_enqueue_tee<F: Future>(future: F) -> F::Output {
    ENQUEUE_TEE_SUPPRESSED.scope((), future).await
}

/// Whether an outer seam owns the current enqueue's tape slot.
pub(super) fn enqueue_tee_suppressed() -> bool {
    ENQUEUE_TEE_SUPPRESSED.try_with(|()| ()).is_ok()
}

/// A relative delay in whole seconds, for the capsule's enqueue comparison.
///
/// Saturating rather than `as`: this module's panic gate denies
/// `arithmetic_side_effects`, and a delay larger than `i64::MAX` seconds is a
/// caller error, not something to wrap around on.
/// What an enqueue call asked for, as the caller stated it.
///
/// Kept as three cases rather than one `Option<i64>` because a deadline and a
/// delay are not interchangeable at the comparison: the delay recorded for an
/// absolute enqueue is `deadline - now`, which differs between capture and
/// replay purely because time passed, so comparing an absolute enqueue by its
/// delay would either diverge on every faithful replay or — as it did — have
/// to skip the comparison entirely and let a changed deadline through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueSchedule {
    /// Run as soon as a worker takes it.
    Immediate,
    /// Run after a relative delay. Kept exact: capture records whole seconds
    /// rounded up, and a v3 capsule recorded them cut off.
    After(std::time::Duration),
    /// Run at an absolute instant.
    At(Timestamp),
}

pub fn delay_seconds(delay: std::time::Duration) -> i64 {
    // Rounded up, as capture records it: a positive sub-second delay is not
    // immediate.
    let secs = delay
        .as_secs()
        .saturating_add(u64::from(delay.subsec_nanos() > 0));
    i64::try_from(secs).unwrap_or(i64::MAX)
}

/// The delay capture records for `due_at - now`: whole seconds, rounded up,
/// as replay computes it in `delay_seconds`.
#[cfg(any(test, feature = "reporting"))]
pub(super) const fn recorded_delay(delay: SignedDuration) -> i64 {
    let secs = delay.as_secs();
    if delay.subsec_nanos() > 0 {
        secs.saturating_add(1)
    } else {
        secs
    }
}

/// No capsule support compiled in: never a replay.
#[cfg(not(feature = "reporting"))]
pub(super) const fn replayed_enqueue(
    _name: &str,
    _payload: &Value,
    _schedule: EnqueueSchedule,
) -> Option<AutumnResult<()>> {
    None
}

/// The payload form both sides of a replay agree on: the caller's own args,
/// with the framework's envelopes peeled off.
///
/// Two envelopes can wrap an enqueue between the caller and the backend — the
/// `#[job(version = N)]` payload-version wrapper and the tracked-job envelope —
/// and they are applied at *different* depths from the two seams' points of
/// view. The replay guard sits on the free functions, which still hold the raw
/// args; the capture tee sits on the client, which already holds the wrapped
/// ones. Recording and comparing the peeled form makes the two agree.
///
/// Peeling the tracking envelope also removes a value that could never match:
/// it carries a hash of a freshly-minted polling token, different on every
/// enqueue.
#[cfg(feature = "reporting")]
pub(super) fn capsule_job_payload(payload: &Value) -> Value {
    let (_, unversioned) = crate::payload_version::split_version(payload);
    let (_, untracked) = crate::job_tracking::take_tracked_payload(unversioned.clone());
    untracked
}

/// Tee an enqueue that reached a backend into the in-flight request's capsule.
///
/// Recorded at the one point every client path funnels through, and only after
/// the enqueue is about to be performed for real: an enqueue that was rejected
/// before reaching a backend is not an effect the failing run had.
/// A reserved enqueue tape slot, held across the backend call.
///
/// Zero-sized without `reporting`, so the two-phase seam costs an enqueue
/// nothing on a build with no capsules.
#[cfg(not(feature = "reporting"))]
pub(super) type EnqueueSlot = ();

/// No capsule support compiled in: nothing to reserve.
#[cfg(not(feature = "reporting"))]
pub(super) const fn reserve_enqueue(_payload: &Value) -> Option<EnqueueSlot> {
    None
}

/// No capsule support compiled in: nothing to fill.
#[cfg(not(feature = "reporting"))]
pub(super) const fn fill_enqueue(
    _slot: Option<EnqueueSlot>,
    _name: &str,
    _due_at: Option<Timestamp>,
    _now: Timestamp,
    _error: Option<&AutumnError>,
) {
}

/// A reserved enqueue tape slot, held across the backend call.
///
/// Two-phase for the same two reasons the outbound-HTTP recorder is: the tape
/// *position* is taken before the backend is asked, so concurrent enqueues land
/// in initiation order — the order replay consumes them in — and the *outcome*
/// is filled in afterwards, so a backend rejection is recorded as the failure
/// it was rather than as a success the handler never saw.
#[cfg(feature = "reporting")]
pub(super) struct EnqueueSlot {
    scope: Arc<crate::capsule::CaptureScope>,
    index: usize,
    payload: Value,
    /// The absolute deadline the caller gave, before a past one was run at
    /// once (#2351 item 18).
    requested_due_at: Option<Timestamp>,
}

/// Reserve an enqueue slot that keeps the deadline the caller gave.
#[cfg(feature = "reporting")]
pub(super) fn reserve_enqueue_due(
    payload: &Value,
    requested: Option<Timestamp>,
) -> Option<EnqueueSlot> {
    let mut slot = reserve_enqueue(payload)?;
    slot.requested_due_at = requested;
    Some(slot)
}

/// No capsule support compiled in: there is no slot.
#[cfg(not(feature = "reporting"))]
pub(super) const fn reserve_enqueue_due(
    _payload: &Value,
    _requested: Option<Timestamp>,
) -> Option<EnqueueSlot> {
    None
}

/// Reserve an enqueue slot, when a capsule is being recorded.
#[cfg(feature = "reporting")]
pub(super) fn reserve_enqueue(payload: &Value) -> Option<EnqueueSlot> {
    if enqueue_tee_suppressed() {
        return None;
    }
    let scope = crate::capsule::current_scope()?;
    let index = scope.reserve_job_enqueue()?;
    Some(EnqueueSlot {
        scope,
        index,
        // Cloned only once a slot exists, so an app with capture off never
        // pays for it.
        payload: payload.clone(),
        requested_due_at: None,
    })
}

/// Complete a reserved enqueue slot with what the backend actually did.
#[cfg(feature = "reporting")]
pub(super) fn fill_enqueue(
    slot: Option<EnqueueSlot>,
    name: &str,
    due_at: Option<Timestamp>,
    now: Timestamp,
    error: Option<&AutumnError>,
) {
    let Some(slot) = slot else {
        return;
    };
    if let Some(error) = error {
        note_unrebuildable_enqueue_error(&slot.scope, error);
    }
    slot.scope.fill_job_enqueue(
        slot.index,
        crate::capsule::JobEffect {
            name: name.to_owned(),
            payload: capsule_job_payload(&slot.payload),
            // Not `-`: the panic gate denies `arithmetic_side_effects`, and `Timestamp`
            // subtraction is not total.
            delay_secs: due_at.map(|due| recorded_delay(due.duration_since(now))),
            due_at,
            // Kept only when the deadline had passed and the job ran at once.
            requested_due_at: due_at.map_or(slot.requested_due_at, |_| None),
            // `message`, not `Display`: recorded on the capsule tape.
            error: error.map(crate::AutumnError::message),
            error_status: error.map(|error| error.status().as_u16()),
        },
    );
}
