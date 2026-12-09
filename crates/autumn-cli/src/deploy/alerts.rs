//! Alerts on a halted rollout or on drift.

use autumn_web::alerts::{Alert, AlertChannel, AlertCondition};
use autumn_web::config::{AutumnConfig, Env};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;

use super::db_target::deploy_profile_env_overlay;
use super::fleet;
use super::release_files::{first_dir_with_file, manifest_project_dirs};
use super::resolved::canonicalize_deploy_profile;
use super::runtime_config::{
    deep_merge_toml, load_runtime_config, profile_inline_lookup_names,
    profile_section_from_base_toml,
};
use super::types::{DeployError, FleetHalt};

// ── Alerts on a halted rollout or on drift (#2267) ──────────────────────────
//
// Best-effort, like `db::backup`: load the config, build the channels `autumn alert test`
// uses and deliver directly. It never changes the command's exit code.

/// Build alert channels from `alerts`/`http`, already resolved.
///
/// Check `[alerts] enabled` first, the master switch (review finding on
/// #2267: a disabled config with transport credentials left in place must
/// send nothing). `is_active()` checks `enabled` AND a set destination.
/// Return an empty list when either check fails. An empty list is a no-op
/// downstream.
pub(super) fn alert_channels_for(
    alerts: &autumn_web::alerts::AlertConfig,
    http: &autumn_web::config::HttpConfig,
) -> Vec<Arc<dyn AlertChannel>> {
    if !alerts.is_active() {
        return Vec::new();
    }
    let client = autumn_web::http::Client::from_config(&http.client);
    crate::alert::configured_http_channels(alerts, &client)
}

/// Read `[alerts]` and `[http]` from the raw project TOML layers alone — no
/// env-var overlay yet (the caller applies one — see
/// [`apply_alert_env_overrides`]), no full [`AutumnConfig`] deserialize.
/// Mirrors [`declared_server_port_in`]'s own merge of base `autumn.toml` ←
/// inline `[profile.<name>]` ← `autumn-<profile>.toml`.
///
/// Review finding on #2267: [`load_runtime_config`] can fail on a section
/// this command does not even use (a bad `[scheduler]`/`[database]` value),
/// the exact case [`status_public_port`] already degrades gracefully for
/// the port. Without this, that same failure would ALSO silence a valid
/// `[alerts]` destination — exactly the incident an operator most needs to
/// hear about. Deserializing only `alerts`/`http` out of the merged TOML
/// ignores every other top-level key, so a bad value there can not break
/// this the way it breaks the full `AutumnConfig` deserialize.
///
/// [`declared_server_port_in`]: super::db_target::declared_server_port_in
/// [`status_public_port`]: super::db_target::status_public_port
pub(super) fn declared_alert_config_in(
    dirs: &[PathBuf],
    profile_raw: &str,
) -> Option<(
    autumn_web::alerts::AlertConfig,
    autumn_web::config::HttpConfig,
)> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct AlertsHttpTomlRoot {
        alerts: autumn_web::alerts::AlertConfig,
        http: autumn_web::config::HttpConfig,
    }

    let mut merged = toml::Value::Table(toml::map::Map::new());
    let base_toml: Option<toml::Value> = first_dir_with_file(dirs, "autumn.toml")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
    let canonical = canonicalize_deploy_profile(profile_raw);
    if let Some(base) = &base_toml {
        deep_merge_toml(&mut merged, base.clone());
        for name in profile_inline_lookup_names(&canonical) {
            if let Some(section) = profile_section_from_base_toml(base, name) {
                deep_merge_toml(&mut merged, section);
            }
        }
    }
    for name in autumn_web::config::profile_override_file_lookup_names(&canonical, profile_raw) {
        let Some(path) = first_dir_with_file(dirs, &format!("autumn-{name}.toml")) else {
            continue;
        };
        // An unreadable or malformed override fails the whole read: an override exists to
        // change or disable a destination, so falling back to a lower layer could page a
        // destination it meant to replace.
        let text = std::fs::read_to_string(&path).ok()?;
        let overlay: toml::Value = toml::from_str(&text).ok()?;
        deep_merge_toml(&mut merged, overlay);
        break;
    }

    // `strict_config` rejects an unknown key under `[alerts]`/`[http]`, but plain deserialize
    // ignores it, so a typo like `enabeld` would leave `enabled` defaulted to `true`. Reject
    // it with the same schema check.
    if merged_alerts_or_http_has_unknown_key(&merged) {
        return None;
    }

    let root: AlertsHttpTomlRoot = merged.try_into().ok()?;
    Some((root.alerts, root.http))
}

/// Whether `merged` has an unrecognized key under `alerts` or `http`.
///
/// Reuses [`AutumnConfig::validate_toml`]/[`AutumnConfig::get_schema_keys`]
/// — the same schema check `strict_config` runs on the primary path —
/// filtered to `alerts`/`http` paths only, so an unrelated unknown
/// top-level root (a plugin-owned table) is never mistaken for our own
/// error.
pub(super) fn merged_alerts_or_http_has_unknown_key(merged: &toml::Value) -> bool {
    let Ok(toml_str) = toml::to_string(merged) else {
        return false;
    };
    let schema = AutumnConfig::get_schema_keys();
    AutumnConfig::validate_toml(&toml_str, &schema)
        .iter()
        .any(|(path, _)| {
            path == "alerts"
                || path.starts_with("alerts.")
                || path == "http"
                || path.starts_with("http.")
        })
}

/// Load `[alerts]` under the TARGET deploy profile. Build its channels.
///
/// Review finding on #2267: the ambient ("ambient" means the operator's
/// shell) profile can differ from the deploy profile, so a plain
/// `AutumnConfig::load()` can miss a production-only destination or send a
/// production incident to a dev one. Use [`load_runtime_config`] instead —
/// the same forced-profile load `run` uses for `check`/`rollback`/`up`. On
/// failure, fall back to [`declared_alert_config_in`] rather than giving up:
/// see its own doc for why and its narrower limitation.
pub(super) fn deploy_alert_channels_for_profile(profile: &str) -> Vec<Arc<dyn AlertChannel>> {
    if let Ok(config) = load_runtime_config(profile) {
        return alert_channels_for(&config.alerts, &config.http);
    }
    let Some((alerts, http)) = declared_alert_config_in(&manifest_project_dirs(), profile) else {
        eprintln!("  \u{26A0} alert skipped: could not load configuration for profile {profile}");
        return Vec::new();
    };
    // The TOML-only fallback still applies `AUTUMN_ALERTS__*`/`AUTUMN_HTTP__*` overrides: env
    // vars are the documented way to supply a secret, and `AUTUMN_ALERTS__ENABLED=false` must
    // silence a TOML-configured destination.
    //
    // If `.env.<profile>` cannot be read, fall back to bare OS env: OS env vars are the
    // highest-priority layer and must still apply.
    let (alerts, http) = match deploy_profile_env_overlay(profile) {
        Ok(env) => apply_alert_env_overrides(alerts, http, &env),
        Err(_) => apply_alert_env_overrides(alerts, http, &autumn_web::config::OsEnv),
    };
    alert_channels_for(&alerts, &http)
}

/// Apply the same `AUTUMN_ALERTS__*`/`AUTUMN_HTTP__*` env overrides the
/// primary [`load_runtime_config`] path applies (issue #2267 review).
///
/// Reuses [`AutumnConfig::apply_env_overrides_with_env`] verbatim on a
/// scratch value — the exact method `AutumnConfig::load_with_env` itself
/// calls — so this can never drift from the primary path's env semantics.
/// Every OTHER section of the scratch value is a throwaway default; only
/// `alerts`/`http` are read back out.
pub(super) fn apply_alert_env_overrides(
    alerts: autumn_web::alerts::AlertConfig,
    http: autumn_web::config::HttpConfig,
    env: &dyn Env,
) -> (
    autumn_web::alerts::AlertConfig,
    autumn_web::config::HttpConfig,
) {
    let mut scratch = AutumnConfig {
        alerts: Box::new(alerts),
        http,
        ..AutumnConfig::default()
    };
    scratch.apply_env_overrides_with_env(env);
    (*scratch.alerts, scratch.http)
}

/// Send `alert` to every channel in `channels`.
///
/// Use a short-lived runtime, like `autumn alert test` does. Log a failed
/// delivery. Do not stop for it. This must never change the command's exit
/// code. Do nothing when `channels` is empty. This happens when `[alerts]`
/// has no channel set.
pub(super) fn deliver_alert(channels: &[Arc<dyn AlertChannel>], alert: &Alert) {
    if channels.is_empty() {
        return;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("  \u{26A0} alert not sent: could not start async runtime: {e}");
            return;
        }
    };
    runtime.block_on(async {
        for channel in channels {
            if let Err(error) = channel.deliver(alert).await {
                eprintln!(
                    "  \u{26A0} alert not delivered via {}: {error}",
                    channel.name()
                );
            }
        }
    });
}

/// Join host names into one alert-detail value. Return an empty string for
/// an empty list — for example, when no host was torn down.
pub(super) fn join_hosts(hosts: &[String]) -> String {
    hosts.join(", ")
}

/// Join `(host, reason)` pairs into one alert-detail value.
pub(super) fn join_host_reasons(pairs: &[(String, &'static str)]) -> String {
    pairs
        .iter()
        .map(|(host, reason)| format!("{host}: {reason}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Build the alert for a halted fleet rollout (issue #2267, AC-6 of #1621).
///
/// This is a pure function. It does no I/O. So a test can call it directly.
/// It reuses the `ScheduledTaskFailure` condition. It does not add a new
/// `AlertCondition` variant. Issue #1743 made the same choice for a failed
/// backup upload. A halted rollout is also a task the framework runs, and
/// it did not finish.
///
/// Every field on `halt` is a host name or a fixed operation label (see
/// [`FleetHalt`]). So this alert can never carry a shell line or a raw
/// driver error.
///
/// Its dedup key includes `app_name` and `profile`, so a halt on staging
/// and a halt on production never merge into one incident, and neither do
/// two different apps' `prod` halts, even when they share a `PagerDuty`
/// routing key (review findings on #2267 — matches [`build_drift_alert`]'s
/// existing scoping, extended with the app name).
///
/// Sets its own `where_to_look` (review finding on #2267): the
/// `ScheduledTaskFailure` default is `/actuator/tasks`, an app runtime
/// endpoint with no fleet or rollout data. `autumn deploy status` is the
/// command that shows the fleet's actual state.
pub(super) fn build_fleet_halted_alert(halt: &FleetHalt, app_name: &str, profile: &str) -> Alert {
    let alert = Alert::trigger(
        AlertCondition::ScheduledTaskFailure,
        format!("scheduled_task_failure:deploy-fleet-halted:{app_name}:{profile}"),
    )
    .title("Fleet rollout halted")
    .summary(halt.to_string())
    .where_to_look("autumn deploy status")
    .detail("app_name", app_name)
    .detail("profile", profile)
    .detail("failed_host", halt.failed_host.clone())
    .detail("failed_step", halt.failed_step)
    .detail("rolled_back", join_hosts(&halt.rolled_back))
    .detail("torn_down", join_hosts(&halt.torn_down))
    .detail("still_on_new", join_hosts(&halt.still_on_new))
    .detail("degraded", join_host_reasons(&halt.degraded))
    .detail(
        "route_removal_failed",
        join_host_reasons(&halt.route_removal_failed),
    )
    .detail("manual", join_host_reasons(&halt.manual));
    match halt.risk() {
        Some(risk) => alert.detail("risk", risk),
        None => alert,
    }
    .build()
}

/// Send an alert for a halted fleet rollout (issue #2267, AC-6 of #1621).
///
/// Loads `[alerts]` under `profile`, the TARGET deploy profile — not the
/// operator's ambient shell profile. This runs on any halt, if `[alerts]`
/// names a channel there. If no channel is set, this does nothing. So an
/// operator with no alert channel sees the same behavior as before. They
/// see a message and a non-zero exit.
pub(super) fn emit_fleet_halted_alert(halt: &FleetHalt, app_name: &str, profile: &str) {
    let channels = deploy_alert_channels_for_profile(profile);
    deliver_alert(
        &channels,
        &build_fleet_halted_alert(halt, app_name, profile),
    );
}

/// Write a one-line summary of a [`fleet::DriftReport`] for an alert.
pub(super) fn drift_alert_summary(report: &fleet::DriftReport) -> String {
    let mut parts = Vec::new();
    if report.version_drift {
        parts.push(format!(
            "{} known release(s) are live at once",
            report.known_releases().len()
        ));
    }
    if !report.state_drift.is_empty() {
        parts.push(format!(
            "{} host(s) have state drift",
            report.state_drift.len()
        ));
    }
    parts.join("; ")
}

/// Build the alert for drift found by `deploy status --strict` (issue #2267,
/// AC-6 of #1621).
///
/// This is a pure function. It does no I/O. Its dedup key includes
/// `app_name` and `profile`, so drift on staging and drift on production
/// never merge into one alert, and neither do two different apps' `prod`
/// drift (review finding on #2267).
///
/// It carries the same reason strings `fleet::fleet_drift` already prints —
/// never a raw driver error. So it needs no secrets check beyond what
/// `DriftReport` already gives.
///
/// Sets its own `where_to_look`, same reason as [`build_fleet_halted_alert`]
/// (review finding on #2267).
pub(super) fn build_drift_alert(
    report: &fleet::DriftReport,
    app_name: &str,
    profile: &str,
) -> Alert {
    Alert::trigger(
        AlertCondition::ScheduledTaskFailure,
        format!("scheduled_task_failure:deploy-drift:{app_name}:{profile}"),
    )
    .title("Fleet drift detected")
    .summary(drift_alert_summary(report))
    .where_to_look("autumn deploy status")
    .detail("app_name", app_name)
    .detail("profile", profile)
    .detail("version_drift", report.version_drift.to_string())
    .detail("state_drift", join_host_reasons(&report.state_drift))
    .build()
}

/// Send an alert for drift found by `deploy status --strict` (issue #2267,
/// AC-6 of #1621). This is the cron path in `docs/guide/fleet-deploys.md`.
///
/// Loads `[alerts]` under `profile`, the TARGET deploy profile — not the
/// operator's ambient shell profile. This does nothing if `[alerts]` has no
/// channel set there. The caller must call this only in `--strict` mode. A
/// plain `deploy status` check must never page anyone.
pub(super) fn emit_drift_alert(report: &fleet::DriftReport, app_name: &str, profile: &str) {
    let channels = deploy_alert_channels_for_profile(profile);
    deliver_alert(&channels, &build_drift_alert(report, app_name, profile));
}

/// Build the typed halt error from the recorded per-host outcomes (issue #1621,
/// AC-3).
///
/// Secrets discipline: every field is a host name or a `&'static str` op label —
/// never a shell line, a remote path, or a formatted driver error (a migration
/// failure's source can embed the database URL).
///
/// The lists describe the FINAL state, so this must be built after compensation:
/// a host the fleet rolled back is `rolled_back`, and a host whose rollback FAILED
/// stays in `still_on_new` — reporting the attempt instead of the result is how an
/// operator ends up believing a mixed fleet converged.
///
/// `degraded` is passed in rather than derived, because a degraded host that was
/// later compensated no longer carries that state in its outcome slot and its
/// housekeeping debris outlives the rollback.
pub(super) fn fleet_halted(
    plan: &fleet::FleetPlan,
    outcomes: &[fleet::HostOutcome],
    degraded: &[(String, &'static str)],
    failed_host: String,
    failed_step: &'static str,
) -> DeployError {
    let named = |want: fn(&fleet::HostOutcome) -> bool| -> Vec<String> {
        plan.hosts
            .iter()
            .zip(outcomes)
            .filter(|(_, outcome)| want(outcome))
            .map(|(host, _)| host.host.clone())
            .collect()
    };
    DeployError::FleetHalted(Box::new(FleetHalt {
        failed_host,
        failed_step,
        rolled_back: named(|o| {
            matches!(
                o,
                fleet::HostOutcome::RolledBack { .. } | fleet::HostOutcome::CompensatedRollback
            )
        }),
        torn_down: named(|o| {
            matches!(
                o,
                fleet::HostOutcome::TornDown { .. }
                    | fleet::HostOutcome::CompensatedTeardown
                    | fleet::HostOutcome::CompensatedTeardownRouteFailed { .. }
            )
        }),
        // Same predicate as the summary table, so the error and the table agree.
        still_on_new: named(fleet::HostOutcome::on_new_release),
        degraded: degraded.to_vec(),
        route_removal_failed: plan
            .hosts
            .iter()
            .zip(outcomes)
            .filter_map(|(host, outcome)| match outcome {
                fleet::HostOutcome::CompensatedTeardownRouteFailed { failed_step } => {
                    Some((host.host.clone(), *failed_step))
                }
                _ => None,
            })
            .collect(),
        manual: plan
            .hosts
            .iter()
            .zip(outcomes)
            .filter_map(|(host, outcome)| match outcome {
                fleet::HostOutcome::AmbiguousMarkers => {
                    Some((host.host.clone(), fleet::MANUAL_AMBIGUOUS_MARKERS))
                }
                fleet::HostOutcome::Manual { reason } => Some((host.host.clone(), *reason)),
                _ => None,
            })
            .collect(),
    }))
}
