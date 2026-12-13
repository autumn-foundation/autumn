//! Live state, state initializers, the event bus and the job runtime at boot.

use crate::state::AppState;

use super::StateInitializer;

#[cfg(feature = "upgrade")]
/// Install a designated live-state block into `state`, adopting the snapshot a
/// predecessor handed over when this process was started by an in-place
/// upgrade (issue #1674).
///
/// A snapshot this build cannot account for is a hard startup failure, not a
/// silent fallback to `initial`: the predecessor is still serving and still
/// holds the only copy of that state, so exiting here abandons the upgrade and
/// keeps the data. On a cold start there is no snapshot and `initial` is used.
pub(super) fn install_live_state<T>(
    state: &AppState,
    initial: T,
    decode: fn(&crate::upgrade::StateEnvelope) -> Result<T, crate::upgrade::AdoptError>,
) where
    T: crate::upgrade::LiveState,
{
    if let Some(existing) = state.extension::<crate::upgrade::LiveStateRegistry>() {
        state.insert_extension(crate::upgrade::LiveStateInstallFailure(format!(
            "an app may designate only one block of live state for in-place upgrades, but \
             both {} and {} were designated; carrying just one of two designated blocks \
             would be the silent state loss this feature exists to prevent",
            existing.type_name(),
            std::any::type_name::<T>(),
        )));
        return;
    }

    let value = match crate::upgrade::carried_snapshot_path() {
        None => initial,
        Some(path) => {
            match crate::upgrade::read_snapshot(&path).and_then(|envelope| {
                let decoded = decode(&envelope);
                if decoded.is_ok() {
                    tracing::info!(
                        state = std::any::type_name::<T>(),
                        from_version = envelope.version,
                        to_version = T::VERSION,
                        generation = envelope.generation,
                        "adopted the live state handed over by the previous build"
                    );
                }
                decoded
            }) {
                Ok(value) => value,
                Err(error) => {
                    state.insert_extension(crate::upgrade::LiveStateInstallFailure(format!(
                        "the previous build's live state cannot be carried into this one \
                         ({}): {error}. The previous build keeps serving; fix the \
                         migration (autumn_web::state_migration!) and try the upgrade again",
                        std::any::type_name::<T>(),
                    )));
                    return;
                }
            }
        }
    };

    // A successor installs its state frozen. It accepts as soon as it adopts the
    // socket, but until readiness the upgrade can be abandoned and the
    // predecessor resumes from its snapshot: a write acknowledged here would be
    // lost, so it is refused and retried. `unfreeze_adopted_live_state` lifts it
    // at readiness.
    let handle = if crate::upgrade::handoff_requested() {
        crate::upgrade::LiveStateHandle::new_frozen(value)
    } else {
        crate::upgrade::LiveStateHandle::new(value)
    };
    state.insert_extension(crate::upgrade::LiveStateRegistry::new(&handle));
    state.insert_extension(handle);
}

#[cfg(feature = "upgrade")]
/// Make an adopted live-state block writable, once this build has finished
/// starting up and is about to release its predecessor (#1674).
///
/// A no-op on a cold start (the block was never frozen) and for an app that
/// designated none.
pub(super) fn unfreeze_adopted_live_state(state: &AppState) {
    if !crate::upgrade::handoff_requested() {
        return;
    }
    if let Some(registry) = state.extension::<crate::upgrade::LiveStateRegistry>() {
        // Journal before unfreezing: no write can precede the journal, so the
        // predecessor can take back every write this build acknowledges.
        #[cfg(unix)]
        if let Some(path) = crate::upgrade::journal_path() {
            registry.start_journal(path);
        }
        registry.unfreeze();
    }
}

pub fn run_state_initializers(initializers: Vec<StateInitializer>, state: &AppState) {
    for initializer in initializers {
        initializer(state);
    }
}

/// Wire the typed event bus into the app at build time.
///
/// Builds the [`EventRegistry`](crate::events::EventRegistry) from registered
/// listeners, installs it onto `state` for the [`Events`](crate::events::Events)
/// extractor, appends a job per durable listener so they ride the job runtime
/// (retry + DLQ + restart-safety), and initializes the process-global bus used
/// by the module-level `events::publish`.
/// Build the [`EventRegistry`](crate::events::EventRegistry) from `listeners` and
/// append the synthesized `default`-queue [`JobInfo`](crate::job::JobInfo) for
/// each durable listener to `jobs`, returning the registry.
///
/// This is the pure, DB-free half of [`finalize_event_bus`]: it needs no live
/// `AppState` or database, only the listener set. Both the boot path (through
/// `finalize_event_bus`, which additionally wires the global bus onto live state)
/// and the deliberately DB-free `AUTUMN_DUMP_JOBS=1` dump path
/// ([`dump_jobs_manifest`]) funnel through here, so the emitted manifest can
/// never omit the durable-listener jobs the runtime actually drains.
pub(super) fn synthesize_durable_listener_jobs(
    listeners: Vec<crate::events::ListenerInfo>,
    jobs: &mut Vec<crate::job::JobInfo>,
) -> crate::events::EventRegistry {
    let registry = crate::events::EventRegistry::from_listeners(listeners);
    jobs.extend(registry.durable_job_infos());
    registry
}

pub(super) fn finalize_event_bus(
    listeners: Vec<crate::events::ListenerInfo>,
    jobs: &mut Vec<crate::job::JobInfo>,
    state: &AppState,
) {
    let registry = synthesize_durable_listener_jobs(listeners, jobs);
    state.insert_extension(registry.clone());
    crate::events::init_global_event_bus(&registry, state, None);
}

/// Compute the `AUTUMN_DUMP_JOBS=1` jobs manifest for the dump path.
///
/// Mirrors the boot path's job set: the builder's registered `jobs` PLUS the
/// synthesized `default`-queue jobs that [`finalize_event_bus`] appends for
/// durable listeners before the runtime starts. Without folding those in, an app
/// that registers a durable listener and configures `[jobs.queues]` without
/// `default` would emit a manifest omitting `default`, letting a topology-aware
/// `autumn doctor` accept a fleet where no tier drains the durable-listener jobs.
///
/// Only the pure job-synthesis half of `finalize_event_bus` runs here
/// (via [`synthesize_durable_listener_jobs`]); the dump path is deliberately
/// DB-free, so the live-state/global-bus wiring is skipped. Factored out so the
/// boot and dump paths share one job-preparation seam and so it is unit testable
/// without the process-exiting dump entrypoint.
pub(super) fn dump_jobs_manifest(
    cfg: &crate::config::JobQueuesConfig,
    mut jobs: Vec<crate::job::JobInfo>,
    listeners: Vec<crate::events::ListenerInfo>,
    background_queues: &[String],
) -> String {
    synthesize_durable_listener_jobs(listeners, &mut jobs);
    crate::job::render_jobs_manifest(cfg, &jobs, background_queues)
}

/// `jobs` with the `pin` and `workers` of a `[roles.<name>]` preset applied
/// (#3543). Logs a warning when the preset `pin` replaces a different
/// `jobs.pin`, for example one from `AUTUMN_JOBS__PIN` or `autumn serve --pin`.
pub(super) fn role_job_config(
    role: &crate::config::Role,
    jobs: &crate::config::JobConfig,
) -> crate::config::JobConfig {
    if let Some(pin) = role.pin()
        && !jobs.pin.is_empty()
        && jobs.pin != pin
    {
        tracing::warn!(
            role = role.name(),
            preset_pin = ?pin,
            ignored_pin = ?jobs.pin,
            "the [roles.{}] pin replaces jobs.pin",
            role.name()
        );
    }
    role.jobs_config(jobs).into_owned()
}

pub(super) fn initialize_job_runtime(
    jobs: Vec<crate::job::JobInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    config: &crate::config::JobConfig,
    run_workers: bool,
) -> crate::AutumnResult<()> {
    crate::job::clear_global_job_client();
    if jobs.is_empty() {
        Ok(())
    } else {
        crate::job::start_runtime(jobs, state, shutdown, config, run_workers)
    }
}
