//! The task scheduler: fixed-delay and cron tasks.

use crate::time::cron::CronZoned;
use std::any::Any;
use std::sync::Arc;

use futures::FutureExt as _;
use tracing::Instrument as _;

use crate::config::AutumnConfig;
use crate::state::AppState;

use super::StartupHook;

/// The scheduled tasks that `capabilities` lets this process run, in order.
///
/// A task named in `retention_task_names` runs with the `retention`
/// capability. Every other task runs with the `scheduler` capability.
pub(super) fn scheduled_tasks_for_capabilities(
    tasks: Vec<crate::task::TaskInfo>,
    retention_task_names: &[String],
    capabilities: crate::config::RoleCapabilities,
) -> Vec<crate::task::TaskInfo> {
    tasks
        .into_iter()
        .filter(|task| {
            if retention_task_names.contains(&task.name) {
                capabilities.retention
            } else {
                capabilities.scheduler
            }
        })
        .collect()
}

/// Start scheduled tasks in background Tokio tasks.
///
/// Each task runs in its own spawned task with error logging.
/// Uses `tokio::time` for fixed-delay scheduling and `croner` for cron-based
/// scheduling. The `shutdown` token is used to stop cron loops gracefully when
/// the server receives a termination signal.
#[allow(clippy::cast_possible_truncation)]
#[allow(clippy::cognitive_complexity)]
#[allow(dead_code)]
pub(super) fn start_task_scheduler(
    tasks: Vec<crate::task::TaskInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
) {
    if let Err(error) = start_task_scheduler_with_config(
        tasks,
        state,
        shutdown,
        &crate::config::SchedulerConfig::default(),
    ) {
        tracing::error!(error = %error, "scheduled task runtime initialization failed");
    }
}

#[allow(clippy::cast_possible_truncation)]
#[allow(clippy::cognitive_complexity)]
pub fn start_task_scheduler_with_config(
    tasks: Vec<crate::task::TaskInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    scheduler_config: &crate::config::SchedulerConfig,
) -> crate::AutumnResult<()> {
    tracing::info!(count = tasks.len(), "Starting scheduled tasks");
    let coordinator = crate::scheduler::coordinator_from_config(scheduler_config, state)?;
    let lease_ttl = std::time::Duration::from_secs(scheduler_config.lease_ttl_secs);
    for task_info in &tasks {
        let schedule_desc = task_info.schedule.to_string();
        tracing::info!(
            name = %task_info.name,
            schedule = %schedule_desc,
            coordination = %task_info.coordination,
            scheduler_backend = coordinator.backend(),
            replica_id = coordinator.replica_id(),
            lease_ttl_secs = scheduler_config.lease_ttl_secs,
            "Registered task"
        );
    }

    let mut cron_tasks: Vec<CronTaskSpec> = Vec::new();

    for task_info in tasks {
        let state = state.clone();
        let name = task_info.name.clone();
        let handler = task_info.handler;
        let coordination = task_info.coordination;
        let schedule_desc = task_info.schedule.to_string();
        state.task_registry.register_scheduled(
            &name,
            &schedule_desc,
            coordination,
            coordinator.backend(),
            coordinator.replica_id(),
        );

        match task_info.schedule {
            crate::task::Schedule::FixedDelay(delay) => {
                let coordinator = Arc::clone(&coordinator);
                let shutdown = shutdown.child_token();
                crate::sim::spawn_app_task(&state.clone(), async move {
                    loop {
                        state.task_registry.record_next_run_at(
                            &name,
                            &format_next_task_run_after(state.clock().now(), delay),
                        );
                        tokio::select! {
                            // Fixed branch order, so a sim replays it (#3067).
                            biased;
                            () = shutdown.cancelled() => break,
                            () = tokio::time::sleep(delay) => {
                                execute_fixed_delay_task(
                                    name.clone(),
                                    state.clone(),
                                    handler,
                                    delay,
                                    coordination,
                                    Arc::clone(&coordinator),
                                    lease_ttl,
                                    shutdown.clone(),
                                )
                                .await;
                            }
                        }
                    }
                });
            }
            crate::task::Schedule::Cron {
                expression,
                timezone,
            } => {
                cron_tasks.push(CronTaskSpec {
                    name,
                    expression,
                    timezone,
                    coordination,
                    handler,
                });
            }
        }
    }

    run_cron_scheduler(cron_tasks, state, shutdown, &coordinator, lease_ttl);

    Ok(())
}

/// The boot warning for an `in_process` scheduler that runs fleet tasks while
/// a hint shows more than one replica. Each replica would run each tick
/// (issue #3052). `None` when there is nothing to warn about.
pub(super) fn in_process_fleet_warning(
    config: &AutumnConfig,
    tasks: &[crate::task::TaskInfo],
    env: &dyn crate::config::Env,
) -> Option<String> {
    let has_fleet_task = tasks
        .iter()
        .any(|task| task.coordination == crate::task::TaskCoordination::Fleet);
    if !has_fleet_task {
        return None;
    }
    let replicas = env.var("AUTUMN_REPLICAS").ok();
    let kubernetes = env.var("KUBERNETES_SERVICE_HOST").is_ok();
    let hint = crate::scheduler::in_process_fleet_hint(
        config.scheduler.backend,
        &config.jobs.backend,
        replicas.as_deref(),
        kubernetes,
    )?;
    let fix = if cfg!(feature = "sqlite") {
        "sqlite"
    } else {
        "postgres"
    };
    Some(format!(
        "scheduler.backend = \"in_process\" runs each fleet tick on every replica \
         ({hint}). If more than one replica runs, set scheduler.backend = \"{fix}\". \
         See docs/guide/scheduled-multi-replica.md"
    ))
}

#[allow(unused_variables, clippy::needless_pass_by_value)]
pub(super) fn send_ws_sys_task_msg(
    state: &AppState,
    event: &str,
    name: &str,
    extra: Vec<(&str, serde_json::Value)>,
) {
    #[cfg(feature = "ws")]
    {
        let mut msg = serde_json::json!({
            "event": event,
            "task": name,
            "timestamp": crate::time::compat::rfc3339(state.clock().now()),
        });
        if let Some(map) = msg.as_object_mut() {
            for (k, v) in extra {
                map.insert(k.to_string(), v);
            }
        }
        let _ = state.channels().sender("sys:tasks").send(msg.to_string());
    }
}

/// Milliseconds elapsed since `start` on the app's injected monotonic clock.
///
/// Every scheduled-task duration goes through here so a `#[sim_test]` reports
/// virtual run times (and two same-seed runs agree) instead of real ones.
pub(super) fn task_duration_ms(state: &AppState, start: crate::time::MonotonicInstant) -> u64 {
    let elapsed = state.monotonic().saturating_duration_since(start);
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

pub(super) async fn execute_task_result(
    state: &AppState,
    handler: crate::task::TaskHandler,
    start: crate::time::MonotonicInstant,
    name: &str,
    schedule: &'static str,
    waited: bool,
) -> Result<u64, (u64, String)> {
    // A tick is work a sim drain must see (issue #2967).
    crate::sim::note_drain_progress();
    // A root span per run, so each invocation is its own trace rather than
    // inheriting whatever was current on the scheduler thread.
    let task_span = tracing::info_span!(
        parent: None,
        "scheduled_task",
        otel.kind = "internal",
        task = %name,
        schedule = schedule,
    );
    // The handler is called in the first poll, so `catch_unwind` below also
    // catches a handler that panics before it returns its future, and the
    // meter records that tick too (issue #1720).
    let handler_state = state.clone();
    let future = async move { (handler)(handler_state).instrument(task_span).await };
    let run = crate::cost::WorkRun {
        tenant: None,
        waited,
    };
    let future = crate::cost::meter_work(state, crate::cost::WorkKind::Task, name, run, future);
    let result = std::panic::AssertUnwindSafe(future).catch_unwind().await;
    let duration_ms = task_duration_ms(state, start);

    match result {
        Ok(Ok(())) => Ok(duration_ms),
        // `message`, not `Display`: this string is stored as the task's
        // `last_error`, sent in alerts, and broadcast on `sys:tasks`.
        Ok(Err(e)) => Err((duration_ms, e.message())),
        Err(panic) => Err((duration_ms, format_scheduled_task_panic(panic.as_ref()))),
    }
}

pub(super) fn format_scheduled_task_panic(panic: &(dyn Any + Send)) -> String {
    let detail = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&'static str>().copied())
        .unwrap_or("non-string panic payload");
    format!("scheduled task handler panicked: {detail}")
}

/// Run one tick with `tick` as its [`crate::scheduler::current_tick`], and
/// stop it after `lease_ttl` when one is set.
#[allow(
    clippy::too_many_arguments,
    reason = "one tick: its task, schedule, lease and cost wait"
)]
pub(super) async fn execute_task_result_with_optional_lease_ttl(
    state: &AppState,
    handler: crate::task::TaskHandler,
    start: crate::time::MonotonicInstant,
    name: &str,
    schedule: &'static str,
    lease_ttl: Option<std::time::Duration>,
    tick: crate::scheduler::ScheduledTick,
    waited: bool,
) -> Result<u64, (u64, String)> {
    let run = execute_task_result(state, handler, start, name, schedule, waited);
    // A scheduled task runs outside any request, so its framework
    // transactions get the configured timeouts from here (#3057).
    #[cfg(feature = "db")]
    let run = crate::db::scope_background_tx_timeouts(state, run);
    let run = crate::scheduler::with_tick(tick, run);
    let Some(lease_ttl) = lease_ttl else {
        return run.await;
    };

    tokio::time::timeout(lease_ttl, run)
        .await
        .unwrap_or_else(|_| {
            let duration_ms = task_duration_ms(state, start);
            Err((
                duration_ms,
                format!(
                    "scheduled task exceeded lease TTL of {}s",
                    lease_ttl.as_secs()
                ),
            ))
        })
}

/// Handle the execution of a single fixed-delay task.
#[allow(clippy::cognitive_complexity)]
#[allow(
    clippy::too_many_arguments,
    reason = "one tick: its task, schedule, lease and cost gate"
)]
pub(super) async fn execute_fixed_delay_task(
    name: String,
    state: AppState,
    handler: crate::task::TaskHandler,
    delay: std::time::Duration,
    coordination: crate::task::TaskCoordination,
    coordinator: Arc<dyn crate::scheduler::SchedulerCoordinator>,
    lease_ttl: std::time::Duration,
    shutdown: tokio_util::sync::CancellationToken,
) {
    // Cost gate (#1720). The loop awaits this run, so later ticks wait too.
    let gate = CostGate {
        shutdown,
        waiting: None,
        waited: std::sync::atomic::AtomicBool::new(false),
    };
    let wait_first = CostGate::waits_before_lease(&*coordinator);
    let (lease, tick_key) = loop {
        if wait_first && !gate.wait(&state, &name).await {
            return;
        }
        let tick_key = crate::scheduler::fixed_delay_tick_key(
            &name,
            delay,
            crate::time::clock_unix_duration(state.clock()),
        );
        let lease = match coordinator
            // Pass the delay: replica timers can reach one bucket a full delay apart.
            .try_acquire_for_period(&name, &tick_key, coordination, delay)
            .await
        {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                tracing::debug!(task = %name, tick = %tick_key, "Scheduled task tick already claimed");
                return;
            }
            Err(error) => {
                tracing::warn!(task = %name, tick = %tick_key, error = %error, "Failed to acquire scheduled task lease");
                return;
            }
        };
        // The signal can rise while an expiring lease attempt waits: free the
        // claim (the tick has not run), wait again, and retry the same key.
        if wait_first && CostGate::must_wait(&state, &name) {
            CostGate::free_unrun_claim(lease, &name, &tick_key).await;
            continue;
        }
        break (lease, tick_key);
    };
    state
        .task_registry
        .record_leader(&name, lease.leader_id(), &tick_key);
    if !wait_first && !gate.wait(&state, &name).await {
        release_task_lease(lease, &name, &tick_key).await;
        return;
    }
    tracing::debug!(task = %name, "Running scheduled task");
    state.task_registry.record_start(&name);

    send_ws_sys_task_msg(&state, "started", &name, vec![]);

    let start = state.monotonic();
    let lease_ttl = lease_ttl_for_run(&lease, coordination, lease_ttl);
    let tick = crate::scheduler::ScheduledTick::new(&tick_key, &lease);
    match execute_task_result_with_optional_lease_ttl(
        &state,
        handler,
        start,
        &name,
        "fixed_delay",
        lease_ttl,
        tick,
        gate.waited(),
    )
    .await
    {
        Ok(duration_ms) => {
            state.task_registry.record_success(&name, duration_ms);
            crate::alerts::notify_scheduled_task_recovered(&state, &name);
            tracing::debug!(task = %name, "Task completed");
            send_ws_sys_task_msg(
                &state,
                "success",
                &name,
                vec![("duration_ms", serde_json::json!(duration_ms))],
            );
        }
        Err((duration_ms, error_str)) => {
            state
                .task_registry
                .record_failure(&name, duration_ms, &error_str);
            crate::alerts::notify_scheduled_task_failure(&state, &name, &error_str);
            tracing::warn!(task = %name, error = %error_str, "Task failed");
            send_ws_sys_task_msg(
                &state,
                "failure",
                &name,
                vec![
                    ("duration_ms", serde_json::json!(duration_ms)),
                    ("error", serde_json::json!(error_str)),
                ],
            );
        }
    }

    if let Err(error) = lease.release().await {
        tracing::warn!(task = %name, tick = %tick_key, error = %error, "Failed to release scheduled task lease");
    }
}

/// The cost-signal gate for one scheduled tick (issue #1720).
pub(super) struct CostGate {
    pub(super) shutdown: tokio_util::sync::CancellationToken,
    /// `true` while the tick waits. The cron loop folds later ticks into it.
    pub(super) waiting: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// `true` after the tick waited in a real window. The cost meter reads it.
    pub(super) waited: std::sync::atomic::AtomicBool,
}

impl CostGate {
    /// Wait while the task must defer. Return `false` on shutdown.
    async fn wait(&self, state: &AppState, name: &str) -> bool {
        crate::cost::wait_while_deferred(
            state,
            crate::cost::WorkKind::Task,
            name,
            &self.shutdown,
            self.waiting.as_deref(),
            &self.waited,
        )
        .await
    }

    fn waited(&self) -> bool {
        self.waited.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Free a claim whose tick has not run, so a retry of the same key can
    /// take it again. Every replica then resumes against that one key, so the
    /// tick runs one time. A tick that ran keeps its claim
    /// ([`SchedulerLease::release`](crate::scheduler::SchedulerLease::release)).
    /// A failed delete is tried again a few times. If it still fails, the
    /// claim stays until it expires: the tick may then not run, but it never
    /// runs twice.
    async fn free_unrun_claim(lease: crate::scheduler::SchedulerLease, name: &str, tick_key: &str) {
        const ATTEMPTS: u32 = 5;
        for attempt in 1..=ATTEMPTS {
            match lease.free().await {
                Ok(()) => break,
                Err(error) if attempt < ATTEMPTS => {
                    tracing::debug!(task = %name, tick = %tick_key, attempt, error = %error, "Retrying the free of a deferred tick's claim");
                    tokio::time::sleep(std::time::Duration::from_millis(200 * u64::from(attempt)))
                        .await;
                }
                Err(error) => {
                    tracing::warn!(task = %name, tick = %tick_key, error = %error, "Failed to free the claim of a deferred tick; the tick may not run");
                }
            }
        }
        release_task_lease(lease, name, tick_key).await;
    }

    /// `true` when the tick waits before it takes its lease.
    ///
    /// A `SQLite` lease and a Postgres tick row (#3052) expire, and a wait can
    /// be longer. So with those backends the tick waits first, then takes the
    /// lease and checks the signal again. An in-process lease does not expire,
    /// so the tick waits while it holds it.
    fn waits_before_lease(coordinator: &dyn crate::scheduler::SchedulerCoordinator) -> bool {
        matches!(coordinator.backend(), "sqlite" | "postgres")
    }

    /// `true` when the task must wait now: it is deferrable and the signal is
    /// high.
    fn must_wait(state: &AppState, name: &str) -> bool {
        crate::cost::deferral_signal(state, crate::cost::WorkKind::Task, name).is_some()
    }

    /// The tick no longer needs the reservation: later ticks run again. Call it
    /// on every way out of the lease and wait steps.
    fn release(&self) {
        if let Some(flag) = &self.waiting {
            flag.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

pub(super) async fn release_task_lease(
    lease: crate::scheduler::SchedulerLease,
    name: &str,
    tick_key: &str,
) {
    if let Err(error) = lease.release().await {
        tracing::warn!(task = %name, tick = %tick_key, error = %error, "Failed to release scheduled task lease");
    }
}

/// One cron occurrence to run.
#[derive(Debug, Clone, Copy)]
pub(super) struct CronTick {
    /// The occurrence's scheduled time, in Unix seconds.
    pub(super) unix_secs: u64,
    /// Time from this occurrence to the next. The loop still runs a late
    /// occurrence inside this window, so the claim must hold for all of it.
    pub(super) window: std::time::Duration,
}

impl CronTick {
    /// `true` when `now_unix_secs` is at or after the next occurrence. A zero
    /// window (no next occurrence) is never past.
    const fn is_past_window(self, now_unix_secs: u64) -> bool {
        !self.window.is_zero()
            && now_unix_secs >= self.unix_secs.saturating_add(self.window.as_secs())
    }

    /// `true`, with a debug log, when the state clock is past the window.
    fn is_late(self, state: &AppState, name: &str, tick_key: &str) -> bool {
        let late = self.is_past_window(crate::time::clock_unix_secs(state.clock()));
        if late {
            tracing::debug!(task = %name, tick = %tick_key, "Cron task tick is past its window");
        }
        late
    }
}

/// Handle the execution of a single cron task.
#[allow(clippy::cognitive_complexity)]
#[allow(
    clippy::too_many_arguments,
    reason = "one tick: its task, schedule, lease and cost gate"
)]
pub(super) async fn execute_cron_task(
    name: String,
    state: AppState,
    handler: crate::task::TaskHandler,
    coordination: crate::task::TaskCoordination,
    coordinator: Arc<dyn crate::scheduler::SchedulerCoordinator>,
    lease_ttl: std::time::Duration,
    occurrence: CronTick,
    gate: CostGate,
) {
    let scheduled_key = crate::scheduler::cron_tick_key(&name, occurrence.unix_secs);
    // Cost gate (#1720), as in `execute_fixed_delay_task`. The fold
    // reservation holds until this tick has its lease and is done waiting.
    let wait_first = CostGate::waits_before_lease(&*coordinator);
    let tick_key = scheduled_key;
    let lease = loop {
        if wait_first && !gate.wait(&state, &name).await {
            gate.release();
            return;
        }
        // A cost wait can outlast the tick row (#3071). Another replica can
        // have run this occurrence, and the prune can have deleted its row.
        // Do not claim the occurrence after its window.
        if gate.waited() && occurrence.is_late(&state, &name, &tick_key) {
            gate.release();
            return;
        }
        let lease = match coordinator
            .try_acquire_for_period(&name, &tick_key, coordination, occurrence.window)
            .await
        {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                tracing::debug!(task = %name, tick = %tick_key, "Cron task tick already claimed");
                gate.release();
                return;
            }
            Err(error) => {
                tracing::warn!(task = %name, tick = %tick_key, error = %error, "Failed to acquire cron task lease");
                gate.release();
                return;
            }
        };
        // As in `execute_fixed_delay_task`: the signal can rise during a
        // lease attempt that waited first.
        if wait_first && CostGate::must_wait(&state, &name) {
            CostGate::free_unrun_claim(lease, &name, &tick_key).await;
            continue;
        }
        break lease;
    };
    // The claim can wait too (a pool checkout, a slow query). Check the window
    // again: a claim after the window can have found a pruned row of a tick
    // that ran (#3071). Keep the row, so no replica runs the tick again.
    if occurrence.is_late(&state, &name, &tick_key) {
        gate.release();
        release_task_lease(lease, &name, &tick_key).await;
        return;
    }
    state
        .task_registry
        .record_leader(&name, lease.leader_id(), &tick_key);
    if !wait_first && !gate.wait(&state, &name).await {
        gate.release();
        release_task_lease(lease, &name, &tick_key).await;
        return;
    }
    gate.release();
    tracing::debug!(task = %name, "Running cron task");
    state.task_registry.record_start(&name);

    send_ws_sys_task_msg(&state, "started", &name, vec![]);

    let start = state.monotonic();
    let lease_ttl = lease_ttl_for_run(&lease, coordination, lease_ttl);
    let tick = crate::scheduler::ScheduledTick::new(&tick_key, &lease);
    match execute_task_result_with_optional_lease_ttl(
        &state,
        handler,
        start,
        &name,
        "cron",
        lease_ttl,
        tick,
        gate.waited(),
    )
    .await
    {
        Ok(duration_ms) => {
            state.task_registry.record_success(&name, duration_ms);
            crate::alerts::notify_scheduled_task_recovered(&state, &name);
            tracing::debug!(task = %name, "Cron task completed");
            send_ws_sys_task_msg(
                &state,
                "success",
                &name,
                vec![("duration_ms", serde_json::json!(duration_ms))],
            );
        }
        Err((duration_ms, error_str)) => {
            state
                .task_registry
                .record_failure(&name, duration_ms, &error_str);
            crate::alerts::notify_scheduled_task_failure(&state, &name, &error_str);
            tracing::warn!(task = %name, error = %error_str, "Cron task failed");
            send_ws_sys_task_msg(
                &state,
                "failure",
                &name,
                vec![
                    ("duration_ms", serde_json::json!(duration_ms)),
                    ("error", serde_json::json!(error_str)),
                ],
            );
        }
    }

    if let Err(error) = lease.release().await {
        tracing::warn!(task = %name, tick = %tick_key, error = %error, "Failed to release cron task lease");
    }
}

pub(super) struct CronTaskSpec {
    name: String,
    expression: String,
    timezone: Option<String>,
    coordination: crate::task::TaskCoordination,
    handler: crate::task::TaskHandler,
}

pub(super) fn lease_ttl_for_run(
    lease: &crate::scheduler::SchedulerLease,
    coordination: crate::task::TaskCoordination,
    lease_ttl: std::time::Duration,
) -> Option<std::time::Duration> {
    (coordination == crate::task::TaskCoordination::Fleet && lease.backend() == "postgres")
        .then_some(lease_ttl)
}

pub(super) fn run_cron_scheduler(
    tasks: Vec<CronTaskSpec>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    coordinator: &Arc<dyn crate::scheduler::SchedulerCoordinator>,
    lease_ttl: std::time::Duration,
) {
    if tasks.is_empty() {
        return;
    }

    tracing::info!(count = tasks.len(), "Cron scheduler started");
    for task in tasks {
        let state = state.clone();
        let coordinator = Arc::clone(coordinator);
        let shutdown = shutdown.child_token();
        crate::sim::spawn_app_task(&state.clone(), async move {
            run_cron_task_loop(task, state, shutdown, coordinator, lease_ttl).await;
        });
    }
}

#[allow(clippy::cognitive_complexity)]
pub(super) async fn run_cron_task_loop(
    task: CronTaskSpec,
    state: AppState,
    shutdown: tokio_util::sync::CancellationToken,
    coordinator: Arc<dyn crate::scheduler::SchedulerCoordinator>,
    lease_ttl: std::time::Duration,
) {
    let CronTaskSpec {
        name,
        expression,
        timezone,
        coordination,
        handler,
    } = task;

    let cron = match parse_cron_expression(&expression) {
        Ok(cron) => cron,
        Err(error) => {
            tracing::error!(task = %name, expression = %expression, error = %error, "Failed to create cron job");
            return;
        }
    };
    let timezone = timezone
        .as_deref()
        .map_or(jiff::tz::TimeZone::UTC, |timezone| {
            cron_time_zone(timezone).unwrap_or_else(|| {
                tracing::warn!(task = %name, timezone = %timezone, "Unrecognized timezone; falling back to UTC");
                jiff::tz::TimeZone::UTC
            })
        });
    let mut cursor = CronZoned::new(state.clock().now(), timezone.clone());
    let deferring = Arc::new(std::sync::atomic::AtomicBool::new(false));

    loop {
        let now = CronZoned::new(state.clock().now(), timezone.clone());
        let scheduled_at = match next_cron_occurrence_after(&cron, &cursor, &now) {
            Ok(scheduled_at) => scheduled_at,
            Err(error) => {
                tracing::error!(task = %name, expression = %expression, error = %error, "Failed to compute next cron tick");
                return;
            }
        };
        state.task_registry.record_next_run_at(
            &name,
            &crate::time::compat::rfc3339(scheduled_at.timestamp()),
        );
        let sleep_for = cron_sleep_duration_until(state.clock().now(), &scheduled_at);
        tokio::select! {
            // Fixed branch order, so a sim replays it (#3067).
            biased;
            () = shutdown.cancelled() => break,
            () = tokio::time::sleep(sleep_for) => {
                let woke_at = CronZoned::new(state.clock().now(), timezone.clone());
                match cron_occurrence_is_overdue(&cron, &scheduled_at, &woke_at) {
                    Ok(true) => {
                        tracing::warn!(
                            task = %name,
                            scheduled_at = %scheduled_at,
                            woke_at = %woke_at,
                            "Skipping overdue cron task tick"
                        );
                        cursor = woke_at;
                        continue;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::error!(task = %name, expression = %expression, error = %error, "Failed to evaluate cron tick lateness");
                        return;
                    }
                }
                // Cost gate (#1720): while a tick of this task waits for the
                // cost signal, later ticks fold into it.
                if deferring.load(std::sync::atomic::Ordering::Acquire) {
                    tracing::debug!(task = %name, "cron tick folds into the tick that waits for the cost signal");
                    cursor = scheduled_at;
                    continue;
                }
                // Reserve before the lease attempt, whatever the signal is now, so
                // a slow lease cannot let later ticks pile up behind a signal that
                // rises meanwhile. The tick clears the mark once it waits or leases.
                if crate::cost::is_deferrable(crate::cost::WorkKind::Task, &name) {
                    deferring.store(true, std::sync::atomic::Ordering::Release);
                }
                let occurrence = CronTick {
                    unix_secs: u64::try_from(scheduled_at.timestamp().as_second()).unwrap_or_default(),
                    window: cron_occurrence_window(&cron, &scheduled_at),
                };
                crate::sim::spawn_app_task(&state, execute_cron_task(
                    name.clone(),
                    state.clone(),
                    handler,
                    coordination,
                    Arc::clone(&coordinator),
                    lease_ttl,
                    occurrence,
                    CostGate {
                        shutdown: shutdown.clone(),
                        waiting: Some(Arc::clone(&deferring)),
                        waited: std::sync::atomic::AtomicBool::new(false),
                    },
                ));
                cursor = scheduled_at;
            }
        }
    }
}

/// Render the next fixed-delay run time, `delay` after `now`.
///
/// `now` is passed in (rather than read here) so the caller supplies it from the
/// app's injected clock and the rendered `next_run_at` follows virtual time
/// under a `#[sim_test]`.
///
/// Saturates rather than computing `now + delay`. Once `now` comes from an
/// injected clock it is no longer bounded by real time, and `Timestamp + delay`
/// **panics** on overflow — a clock pinned near `Timestamp::MAX` would kill this
/// scheduler task before its first run, for a value that only ends up in a log
/// line. A delay too large for a `SignedDuration` renders as the far future
/// (`Timestamp::MAX`), the same clamp the job queue applies to its deadlines,
/// rather than as `now` (which would read as "runs immediately").
pub(super) fn format_next_task_run_after(
    now: crate::time::Timestamp,
    delay: std::time::Duration,
) -> String {
    let delta =
        crate::time::SignedDuration::try_from(delay).unwrap_or(crate::time::SignedDuration::MAX);
    crate::time::compat::rfc3339(crate::time_math::saturating_ts_add(now, delta))
}

/// Parses a `#[scheduled(cron = "...")]` expression.
///
/// croner 4 rejects the shorthand step syntax 3.x accepted (`5/5 * * * *`,
/// `/10 * * * *`) unless `sloppy_ranges` is on. Keep it on so an expression
/// that scheduled under the earlier release still schedules under this one.
pub(super) fn parse_cron_expression(
    expression: &str,
) -> Result<croner::Cron, croner::errors::CronError> {
    croner::parser::CronParser::builder()
        .sloppy_ranges(true)
        .build()
        .parse(expression)
}

/// The time zone a `#[scheduled(cron = ..., timezone = ...)]` task runs in, by
/// IANA name. `None` for a name the bundled database does not know.
pub(super) fn cron_time_zone(name: &str) -> Option<jiff::tz::TimeZone> {
    jiff::tz::TimeZone::get(name).ok()
}

pub(super) fn next_cron_occurrence_after(
    cron: &croner::Cron,
    cursor: &CronZoned,
    now: &CronZoned,
) -> Result<CronZoned, croner::errors::CronError> {
    let anchor = if cursor.timestamp() < now.timestamp() {
        now
    } else {
        cursor
    };
    cron.find_next_occurrence(anchor, false)
}

pub(super) fn cron_occurrence_is_overdue(
    cron: &croner::Cron,
    scheduled_at: &CronZoned,
    now: &CronZoned,
) -> Result<bool, croner::errors::CronError> {
    let next_after_scheduled = cron.find_next_occurrence(scheduled_at, false)?;
    Ok(next_after_scheduled.timestamp() <= now.timestamp())
}

/// Time from `scheduled_at` to the next occurrence: the window in which the
/// loop still runs a late `scheduled_at` (see [`cron_occurrence_is_overdue`]).
/// Zero when no next occurrence exists.
pub(super) fn cron_occurrence_window(
    cron: &croner::Cron,
    scheduled_at: &CronZoned,
) -> std::time::Duration {
    cron.find_next_occurrence(scheduled_at, false)
        .ok()
        .and_then(|next| {
            std::time::Duration::try_from(next.timestamp().duration_since(scheduled_at.timestamp()))
                .ok()
        })
        .unwrap_or_default()
}

/// How long to sleep from `now` until `scheduled_at`, saturating at zero for a
/// target already in the past.
///
/// `now` is passed in so the caller supplies it from the app's injected clock.
/// Note the caller must keep this in step with `tokio::time::sleep`: under a
/// `#[sim_test]` both the injected clock and tokio's timer wheel are advanced
/// together by `Sim::advance`, which is what keeps the loop from spinning.
pub(super) fn cron_sleep_duration_until(
    now: crate::time::Timestamp,
    scheduled_at: &CronZoned,
) -> std::time::Duration {
    std::time::Duration::try_from(scheduled_at.timestamp().duration_since(now)).unwrap_or_default()
}

pub(super) async fn run_startup_hooks(
    hooks: &[StartupHook],
    state: AppState,
) -> crate::AutumnResult<()> {
    for hook in hooks {
        hook(state.clone()).await?;
    }
    Ok(())
}
