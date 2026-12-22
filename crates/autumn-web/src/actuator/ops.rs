//! The sensitive operations endpoints: config, loggers, logfile, tasks, jobs,
//! capsules, webhooks and channels.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use super::log_levels::LogLevelChange;
use super::{A11yPosture, ProvideActuatorState};

// ── Config Properties (sensitive) ──────────────────────────────

/// `GET <actuator-prefix>/configprops` -- all config properties with source tracking.
pub async fn configprops_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<serde_json::Value> {
    let props = state.config_props().snapshot();

    Json(serde_json::json!({
        "active_profile": state.profile(),
        "properties": props,
    }))
}

// ── Loggers (sensitive) ────────────────────────────────────────

/// Available log levels for the loggers endpoint.
pub(super) const AVAILABLE_LEVELS: &[&str] = &["trace", "debug", "info", "warn", "error"];

/// Response for `GET <actuator-prefix>/loggers`.
#[derive(Serialize)]
pub struct LoggersResponse {
    current_level: String,
    available_levels: Vec<&'static str>,
    loggers: HashMap<String, String>,
}

/// `GET <actuator-prefix>/loggers` -- view current log levels.
pub async fn loggers_get<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<LoggersResponse> {
    Json(LoggersResponse {
        current_level: state.log_levels().current_level(),
        available_levels: AVAILABLE_LEVELS.to_vec(),
        loggers: state.log_levels().logger_overrides(),
    })
}

/// Request body for `PUT <actuator-prefix>/loggers/{name}`.
#[derive(Deserialize)]
pub struct SetLoggerRequest {
    level: String,
}

/// Whether `name` is a valid `tracing` directive target.
///
/// A directive target is a module path: ASCII alphanumerics plus `_`, `:`, `.`
/// and `-` (e.g. `my_app::module`, `tower-http`, `my.custom.target`). `root`
/// (and the empty string, treated as root) are special-cased. `.` and `-` are
/// valid inside a `tracing` target and are *not* `EnvFilter` directive
/// metacharacters. Anything carrying an `EnvFilter` metacharacter — `=`, `,`,
/// whitespace, `[`, `]`, `{`, `}` — is rejected so a malformed target never
/// reaches the subscriber and the endpoint cannot lie about applying it
/// (issue #1044).
pub(super) fn is_valid_logger_name(name: &str) -> bool {
    if name.is_empty() || name == "root" {
        return true;
    }
    name.chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == ':' || ch == '.' || ch == '-')
}

/// `PUT <actuator-prefix>/loggers/{name}` -- change a logger's level at runtime.
pub async fn loggers_put<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
    Path(name): Path<String>,
    Json(body): Json<SetLoggerRequest>,
) -> impl IntoResponse {
    let level = body.level.to_lowercase();

    if !AVAILABLE_LEVELS.contains(&level.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "status": "error",
                "message": format!(
                    "Invalid level '{}'. Available levels: {}",
                    level,
                    AVAILABLE_LEVELS.join(", ")
                ),
            })),
        );
    }

    // Reject a name carrying an `EnvFilter` metacharacter before it reaches the subscriber (#1044).
    if !is_valid_logger_name(&name) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "status": "error",
                "message": format!(
                    "Invalid logger name '{name}'. Names may contain only \
                     alphanumerics, '_', ':', '.' and '-' (or 'root')."
                ),
            })),
        );
    }

    // Report the actual apply outcome, not handle presence: a change that failed to reach the live
    // subscriber must not report `ok` (#1044).
    match state.log_levels().set_logger_level(&name, &level) {
        LogLevelChange::Applied { previous } => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "message": format!("Logger '{name}' set to '{level}'"),
                "previous": previous,
                "applied": true,
            })),
        ),
        LogLevelChange::Recorded { previous } => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "recorded",
                "message": format!(
                    "Logger '{name}' recorded as '{level}' but not applied: no reload-capable subscriber is installed"
                ),
                "previous": previous,
                "applied": false,
            })),
        ),
        LogLevelChange::Rejected { reason } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Logger '{name}' could not be set to '{level}': {reason}"),
                "applied": false,
            })),
        ),
    }
}

// ── Logfile (sensitive) ────────────────────────────────────────

/// Query parameters for `GET <actuator-prefix>/logfile`.
#[derive(Debug, Deserialize, Default)]
pub struct LogfileQuery {
    /// Minimum log level to include (case-insensitive).
    ///
    /// Valid values: `trace`, `debug`, `info`, `warn`, `error`.
    /// When absent all levels are returned.
    pub level: Option<String>,
    /// Maximum number of entries to return (most-recent N, newest-last).
    pub limit: Option<usize>,
}

/// JSON response shape for `GET <actuator-prefix>/logfile`.
#[derive(Debug, Serialize)]
pub struct LogfileResponse {
    /// Captured log entries, oldest first.
    pub entries: Vec<crate::log::capture::CapturedLogEntry>,
    /// Total entries in the buffer (before `limit` is applied).
    pub total: usize,
    /// `true` when the capture buffer is enabled and populated by the layer.
    pub capture_enabled: bool,
}

/// `GET <actuator-prefix>/logfile` — recent structured log entries.
///
/// Returns entries from the in-memory capture buffer, filtered by `?level=`
/// and capped by `?limit=`. Only available when `actuator.sensitive = true`
/// and `log.capture.enabled = true`.  When capture is disabled the endpoint
/// still responds with `200` and an empty list so API consumers can handle
/// the case uniformly.
///
/// Returns `400 Bad Request` when an unrecognised `?level=` value is supplied
/// so that typos (e.g. `?level=warning`) are rejected rather than silently
/// broadening the response to all captured entries.
pub async fn logfile_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
    axum::extract::Query(query): axum::extract::Query<LogfileQuery>,
) -> Result<axum::Json<LogfileResponse>, (StatusCode, axum::Json<serde_json::Value>)> {
    let min_level = match query.level.as_deref() {
        None => None,
        Some(s) => match crate::log::capture::level_from_str(s) {
            Some(level) => Some(level),
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    axum::Json(serde_json::json!({
                        "error": format!(
                            "invalid level {:?}; valid values: TRACE, DEBUG, INFO, WARN, ERROR",
                            s
                        )
                    })),
                ));
            }
        },
    };

    Ok(match state.log_buffer() {
        None => axum::Json(LogfileResponse {
            entries: vec![],
            total: 0,
            capture_enabled: false,
        }),
        Some(buf) => {
            let total = buf.len();
            let entries = buf.snapshot(min_level, query.limit);
            axum::Json(LogfileResponse {
                entries,
                total,
                capture_enabled: true,
            })
        }
    })
}

// ── Tasks (sensitive) ──────────────────────────────────────────

/// `GET <actuator-prefix>/tasks` -- scheduled task status.
pub async fn tasks_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<serde_json::Value> {
    let registry = state.task_registry();

    Json(serde_json::json!({
        "scheduled_tasks": registry.snapshot(),
        "background_tasks": registry.background_snapshot(),
    }))
}

/// `GET <actuator-prefix>/jobs` -- ad-hoc background job status.
pub async fn jobs_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<serde_json::Value> {
    let jobs = state.job_registry().snapshot();
    let queues = state.job_registry().queue_snapshot();
    let mut body = serde_json::json!({ "jobs": jobs, "queues": queues });
    if let Some(role) = state.process_role() {
        let mut info = serde_json::json!({ "name": role.name(), "base": role.base().as_str() });
        if let Some(pin) = role.pin() {
            info["pin"] = serde_json::json!(pin);
        }
        body["role"] = info;
    }
    Json(body)
}

/// `GET <actuator-prefix>/derivations` -- maintained derived read models
/// (issue #1769).
///
/// Reports every `#[derivation]` this binary declares: its definition hash, the
/// hash and backfill state recorded in `_autumn_derivations`, and its current
/// drift from the source of truth. `drift: 0` on every row is the healthy
/// answer; a nonzero one names the derivation to recompute.
///
/// Sensitive-gated, like `/env` and `/graph`: the document names parent tables,
/// child tables and the columns joining them.
///
/// Each drift figure is one aggregate over a parent table, so this is an
/// operator endpoint rather than a monitoring one. Do not scrape it.
///
/// A process with no database pool answers `503` rather than `404`, so an
/// operator can tell "this build has no such endpoint" apart from "this process
/// has no database to report against".
#[cfg(feature = "db")]
pub async fn derivations_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> axum::response::Response {
    // A shard-only deployment has no control pool; its derivations live on the shards. Only a
    // process with no database at all is a 503.
    let mut report = Vec::new();
    if let Some(pool) = state.pool() {
        // A control failure is one error row, like a shard's, so it does not hide the shards. Only
        // with no shards does it become the response status.
        let statuses = match pool.get().await {
            Ok(mut conn) => crate::derivation::derivation_status(&mut conn).await,
            Err(error) => Err(crate::AutumnError::from(std::io::Error::other(
                error.to_string(),
            ))),
        };
        match statuses {
            Ok(statuses) => report.extend(derivation_report("control", statuses)),
            Err(error) if state.shards().is_some() => report.push(serde_json::json!({
                "target": "control",
                "error": "could not read derivation state",
                "detail": error.to_string(),
            })),
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": "could not read derivation state",
                        "target": "control",
                        "detail": error.to_string(),
                    })),
                )
                    .into_response();
            }
        }
    } else if state.shards().is_none() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "no database pool is configured in this process",
                "hint": "derivation state lives in the `_autumn_derivations` table, so \
                         reporting it needs a database connection",
            })),
        )
            .into_response();
    }
    // A sharded app maintains its derivations on every shard primary, so the control database alone
    // would miss a pending or drifted shard. A shard that cannot answer gets its own error row.
    if let Some(shards) = state.shards() {
        for shard in shards.iter() {
            let target = shard.name();
            let statuses = match shard.primary_pool().get().await {
                Ok(mut conn) => crate::derivation::derivation_status(&mut conn).await,
                Err(error) => Err(crate::AutumnError::from(std::io::Error::other(
                    error.to_string(),
                ))),
            };
            match statuses {
                Ok(statuses) => report.extend(derivation_report(target, statuses)),
                Err(error) => report.push(serde_json::json!({
                    "target": target,
                    "error": "could not read derivation state",
                    "detail": error.to_string(),
                })),
            }
        }
    }
    (StatusCode::OK, Json(report)).into_response()
}

/// One database's derivation statuses as the endpoint's rows, each naming the
/// `target` it was read from (`"control"`, or a shard's name).
#[cfg(feature = "db")]
pub(super) fn derivation_report(
    target: &str,
    statuses: Vec<crate::derivation::DerivationStatus>,
) -> Vec<serde_json::Value> {
    statuses
        .into_iter()
        .map(|status| {
            let mut row = serde_json::to_value(status).unwrap_or_else(
                |error| serde_json::json!({ "error": format!("unserialisable status: {error}") }),
            );
            if let serde_json::Value::Object(ref mut map) = row {
                map.insert(
                    "target".to_owned(),
                    serde_json::Value::String(target.to_owned()),
                );
            }
            row
        })
        .collect()
}

#[cfg(feature = "graph")]
/// `GET <actuator-prefix>/graph` -- the application's architecture graph
/// (issue #1747).
///
/// This is the "retrievable from the running binary" surface: the graph is
/// assembled from the binary's own link-time registrations at startup, so there
/// is no side file to fetch and nothing that can be stale relative to the code
/// that is actually running.
///
/// Sensitive-gated, like `/env` and `/configprops`. The document names every
/// route, its auth requirement, and which table each one touches -- a map of
/// exactly where an attacker would look first, so it is not a public surface.
///
/// The handler reads the graph from the state. Each application serves its
/// own graph (#2520 item 17).
///
/// The endpoint answers `503`, not `404`, when the state has no graph. An
/// operator can then tell "this app published no graph" from "this build has
/// no such endpoint".
pub async fn graph_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> axum::response::Response {
    graph_response(state.architecture_graph_json())
}

#[cfg(feature = "graph")]
/// Render the `/actuator/graph` response for a given installed graph.
///
/// This function is separate from the handler. Tests use it to examine the
/// two branches.
pub(super) fn graph_response(graph: Option<bytes::Bytes>) -> axum::response::Response {
    graph.map_or_else(
        || {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "error": "no architecture graph is installed for this application",
                    "hint": "the graph is published when the application router is built; a \
                             process that serves requests without building one (a bare \
                             `axum::Router` in a test, say) has none to report",
                })),
            )
                .into_response()
        },
        |json| {
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                json,
            )
                .into_response()
        },
    )
}

/// `GET <actuator-prefix>/cost` -- the cost signal, the request cost of
/// each tenant, and the cost of job runs and task ticks (issue #1720).
///
/// Sensitive-gated: tenant ids and their costs are not public. With
/// `[cost] enabled = false` the endpoint answers `{"enabled": false, ...}`.
pub async fn cost_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<serde_json::Value> {
    let signal = state.cost_signal();
    let accountant = state.cost_accountant();
    let snapshot = accountant
        .as_ref()
        .map(crate::cost::CostAccountant::snapshot)
        .unwrap_or_default();
    Json(serde_json::json!({
        "enabled": accountant.is_some(),
        "signal": signal.map(|signal| signal.snapshot()),
        "total": snapshot.total,
        "tenants": snapshot.tenants,
        "jobs": snapshot.jobs,
        "tasks": snapshot.tasks,
    }))
}

/// `GET <actuator-prefix>/shadow` -- shadow-mirroring counters and the most
/// recent primary-vs-shadow divergences (issue #1653).
///
/// Sensitive-gated, like `/tasks` and `/jobs`: the recorded samples are
/// redacted excerpts of real production responses, so this is not a public
/// surface. A replica with mirroring switched off answers with
/// `{"enabled": false, ...}` rather than `404`, so an operator can tell
/// "mirroring is off here" apart from "this build has no such endpoint".
pub async fn shadow_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<crate::shadow::ShadowSnapshot> {
    Json(
        state
            .shadow()
            .map_or_else(crate::shadow::ShadowHandle::disabled_snapshot, |handle| {
                handle.snapshot()
            }),
    )
}

// ── Data capsules (issue #1811) ─────────────────────────────────────────────

#[cfg(feature = "gdpr")]
/// Request body for `POST <actuator-prefix>/capsules/export`.
#[derive(Deserialize)]
pub struct CapsuleExportRequest {
    subject: String,
}

#[cfg(feature = "gdpr")]
/// Request body for `POST <actuator-prefix>/capsules/{import,verify}`.
#[derive(Deserialize)]
pub struct CapsuleNameRequest {
    capsule: String,
}

#[cfg(feature = "gdpr")]
pub(super) fn capsule_error(
    error: &crate::gdpr::portability::DataCapsuleError,
) -> axum::response::Response {
    use crate::gdpr::portability::DataCapsuleError as E;
    let status = match error {
        E::NotConfigured(_) | E::MissingSigningSecret => StatusCode::NOT_IMPLEMENTED,
        E::InvalidName(_) | E::InvalidInput(_) => StatusCode::BAD_REQUEST,
        E::NotEmpty(_) | E::Conflict(_) => StatusCode::CONFLICT,
        E::Integrity(_)
        | E::UnsupportedFormat(_)
        | E::UnknownTable(_)
        | E::RelationshipCycle(_)
        | E::Json { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({"status": "error", "message": error.to_string()})),
    )
        .into_response()
}

#[cfg(feature = "gdpr")]
/// The service and the path of an existing capsule, or the error response.
#[allow(
    clippy::result_large_err,
    reason = "the error is the response itself; it is made once per request"
)]
pub(super) fn existing_capsule<S: ProvideActuatorState>(
    state: &S,
    name: &str,
) -> Result<(crate::gdpr::portability::CapsuleService, std::path::PathBuf), axum::response::Response>
{
    let service = state.data_capsules().map_err(|e| capsule_error(&e))?;
    let path = service.capsule_path(name).map_err(|e| capsule_error(&e))?;
    // `symlink_metadata` does not follow a link, so a link to a capsule
    // outside the directory is "not found".
    let is_real_dir = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir());
    if !is_real_dir {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"status": "error", "message": "capsule not found"})),
        )
            .into_response());
    }
    Ok((service, path))
}

#[cfg(feature = "gdpr")]
/// `POST <actuator-prefix>/capsules/export` -- write a capsule for a subject.
pub async fn capsules_export_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
    Json(body): Json<CapsuleExportRequest>,
) -> axum::response::Response {
    let service = match state.data_capsules() {
        Ok(service) => service,
        Err(e) => return capsule_error(&e),
    };
    let name = crate::gdpr::portability::CapsuleService::capsule_name();
    let path = match service.capsule_path(&name) {
        Ok(path) => path,
        Err(e) => return capsule_error(&e),
    };
    match service.export_to(&body.subject, &path).await {
        Ok(report) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "capsule": name, "report": report})),
        )
            .into_response(),
        Err(e) => capsule_error(&e),
    }
}

#[cfg(feature = "gdpr")]
/// `POST <actuator-prefix>/capsules/verify` -- check a capsule signature and hashes.
pub async fn capsules_verify_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
    Json(body): Json<CapsuleNameRequest>,
) -> axum::response::Response {
    let (service, path) = match existing_capsule(&state, &body.capsule) {
        Ok(found) => found,
        Err(response) => return response,
    };
    match service.verify(&path).await {
        Ok(report) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "report": report})),
        )
            .into_response(),
        Err(e) => capsule_error(&e),
    }
}

#[cfg(feature = "gdpr")]
/// `POST <actuator-prefix>/capsules/import` -- verify, then import a capsule.
pub async fn capsules_import_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
    Json(body): Json<CapsuleNameRequest>,
) -> axum::response::Response {
    let (service, path) = match existing_capsule(&state, &body.capsule) {
        Ok(found) => found,
        Err(response) => return response,
    };
    match service.import_from(&path).await {
        Ok(summary) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "summary": summary})),
        )
            .into_response(),
        Err(e) => capsule_error(&e),
    }
}

#[cfg(feature = "http-client")]
/// Request body for `POST <actuator-prefix>/webhooks/replay`.
#[derive(Deserialize)]
pub struct ReplayRequest {
    pub(super) log_id: crate::webhook_outbound::WebhookDeliveryId,
}

#[cfg(feature = "http-client")]
pub(super) async fn enqueue_webhook_replay_job(log_id: &str) -> Result<(), String> {
    let job_payload = serde_json::json!({
        "log_id": log_id,
        "replay": true,
    });

    let Some(job_client) = crate::job::global_job_client() else {
        return Err("Global job client is not available".to_string());
    };

    job_client
        .enqueue("autumn_webhook_delivery", job_payload)
        .await
        .map_err(|e| format!("Failed to enqueue job: {e}"))
}

#[cfg(feature = "http-client")]
/// `GET <actuator-prefix>/webhooks/dlq` -- list dead-lettered webhook logs.
pub async fn webhooks_dlq_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> impl IntoResponse {
    let Some(manager) = state.webhook_outbound() else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "status": "error",
                "message": "Outbound webhook support is not configured or enabled"
            })),
        )
            .into_response();
    };

    match manager.store().get_dlq_logs().await {
        Ok(logs) => (StatusCode::OK, Json(logs)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Failed to fetch DLQ logs: {}", e)
            })),
        )
            .into_response(),
    }
}

#[cfg(feature = "http-client")]
/// `POST <actuator-prefix>/webhooks/replay` -- replay a dead-lettered webhook log.
pub async fn webhooks_replay_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
    Json(body): Json<ReplayRequest>,
) -> impl IntoResponse {
    let Some(manager) = state.webhook_outbound() else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "status": "error",
                "message": "Outbound webhook support is not configured or enabled"
            })),
        )
            .into_response();
    };

    let log_opt = match manager.store().get_delivery_log(&body.log_id).await {
        Ok(log) => log,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "status": "error",
                    "message": format!("Failed to retrieve log: {}", e)
                })),
            )
                .into_response();
        }
    };

    let Some(log) = log_opt else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Log with ID {} not found", body.log_id)
            })),
        )
            .into_response();
    };

    if !log.is_dlq {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "status": "error",
            "message": format!("Log with ID {} is not in the Dead Letter Queue (DLQ)", body.log_id)
        }))).into_response();
    }

    if let Some(response) =
        blocked_webhook_replay_response(&manager, &log, body.log_id.as_str()).await
    {
        return response;
    }

    let subscription_id = log.subscription_id.clone();
    let original_log = log.clone();
    let log = reset_webhook_replay_log(log);

    if let Err(e) = manager.store().log_delivery(log).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": format!("Failed to update delivery log state: {}", e)
            })),
        )
            .into_response();
    }

    // Enqueue only once the log state is reset in the store.
    if let Err(message) = enqueue_webhook_replay_job(body.log_id.as_str()).await {
        if let Err(rollback_error) = manager.store().replace_delivery_log(original_log).await {
            tracing::error!(
                log_id = %body.log_id,
                "Failed to roll back webhook replay log after enqueue failure: {}",
                rollback_error
            );
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "status": "error",
                    "message": format!("{message}; failed to restore DLQ log state: {rollback_error}")
                })),
            )
                .into_response();
        }

        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "status": "error",
                "message": message
            })),
        )
            .into_response();
    }

    // Reactivate auto-failed subscriptions only after the replay job is queued.
    if let Err(e) = manager
        .store()
        .reactivate_failed_subscription(&subscription_id)
        .await
    {
        tracing::warn!(subscription_id = %subscription_id, "Failed to reactivate subscription during replay: {}", e);
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "message": format!("Replay successfully enqueued for log {}", body.log_id)
        })),
    )
        .into_response()
}

#[cfg(feature = "http-client")]
pub(super) fn reset_webhook_replay_log(
    mut log: crate::webhook_outbound::WebhookDeliveryLog,
) -> crate::webhook_outbound::WebhookDeliveryLog {
    log.is_dlq = false;
    log.attempt = 1;
    log.last_error = None;
    log.response_status = None;
    log.response_body = None;
    log.timestamp = crate::time::ambient_now();
    log
}

#[cfg(feature = "http-client")]
pub(super) async fn blocked_webhook_replay_response(
    manager: &crate::webhook_outbound::WebhookOutboundManager,
    log: &crate::webhook_outbound::WebhookDeliveryLog,
    log_id: &str,
) -> Option<axum::response::Response> {
    let subscription = match manager.store().get_subscription(&log.subscription_id).await {
        Ok(subscription) => subscription,
        Err(e) => {
            return Some(
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "status": "error",
                        "message": format!("Failed to retrieve subscription: {}", e)
                    })),
                )
                    .into_response(),
            );
        }
    };

    let Some(subscription) = subscription else {
        return Some(
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "status": "error",
                    "message": format!(
                        "Subscription {} for replay log {} was not found",
                        log.subscription_id, log_id
                    )
                })),
            )
                .into_response(),
        );
    };

    if subscription.status != crate::webhook_outbound::WebhookSubscriptionStatus::Disabled {
        return None;
    }

    Some(
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "status": "error",
                "message": format!(
                    "Subscription {} is disabled; re-enable it before replaying log {}",
                    log.subscription_id, log_id
                )
            })),
        )
            .into_response(),
    )
}

// ── A11y ───────────────────────────────────────────────────────

/// `GET <actuator-prefix>/a11y` -- scaffold-level accessibility posture.
///
/// Returns a JSON object describing which WCAG 2.1 AA scaffold concerns the
/// application addresses.  Available in all profiles (like `/actuator/health`).
pub async fn a11y_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<A11yPosture> {
    Json(state.a11y_posture())
}

// ── Channels (sensitive) ───────────────────────────────────────

/// `GET <actuator-prefix>/channels` -- get current channel snapshots.
#[cfg(feature = "ws")]
pub async fn channels_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> Json<serde_json::Value> {
    let channels = state.channels().snapshot();
    Json(serde_json::json!({
        "channels": channels,
    }))
}

// ── Tasks Stream (WebSocket) ───────────────────────────────────

/// `GET <actuator-prefix>/tasks/stream` -- stream scheduled task events.
#[cfg(feature = "ws")]
pub async fn tasks_stream_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
    tunnel: crate::http_server::KeepTunnel,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |mut socket| async move {
        // Over HTTP/2, the server keeps the connection while this is held.
        let _tunnel = tunnel;
        let mut rx = state.channels().subscribe("sys:tasks");
        let shutdown = state.shutdown_token();

        loop {
            tokio::select! {
                res = rx.recv() => {
                    match res {
                        Ok(msg) => {
                            let ws_msg = axum::extract::ws::Message::Text(msg.into_string().into());
                            if socket.send(ws_msg).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                () = shutdown.cancelled() => {
                    let _ = socket.send(axum::extract::ws::Message::Close(None)).await;
                    break;
                }
                else => break,
            }
        }
    })
}
