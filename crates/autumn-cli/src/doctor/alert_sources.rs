//! Alert, production and compression resolution.

use super::alerts_mail::is_absolute_http_url_doctor;
use super::toml_sources::{get_merged_toml_table_runtime, read_autumn_toml_table};

/// Resolve whether an operator-alert destination (email and/or webhook URL) is
/// configured, from the environment or the fully-merged effective `[alerts]` (base
/// `autumn.toml` layered with the active profile's `[profile.{name}]` section and
/// `autumn-{profile}.toml` override file, alias-normalized exactly as the runtime).
///
/// Returns `(email, webhook_configured, webhook_url)`, where `email` and
/// `webhook_url` are the RAW resolved `[alerts] email` / `[alerts] webhook_url`
/// values (empty when unset/cleared) so the caller can check both their presence
/// and their syntactic validity — an invalid address, or a non-absolute webhook
/// URL, delivers nothing at runtime. `webhook_configured` already folds in the
/// URL absoluteness and signing-secret requirements.
pub(super) fn resolve_alert_destination() -> (String, bool, String) {
    // Resolve against the merged config the runtime boots with: profile aliases normalized and
    // the profile's inline section and `autumn-{profile}.toml` layered over the base, since
    // either can clear the destination. Env vars still win.
    //
    // Profile selection mirrors `resolve_profile_input`: a blank AUTUMN_ENV is ignored
    // before falling back to AUTUMN_PROFILE, so it cannot downgrade prod to dev.
    let selected_input = std::env::var("AUTUMN_ENV")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("AUTUMN_PROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    let normalized_profile = normalize_alert_profile(&selected_input);
    // The merge flattens the profile into the top-level `[alerts]`, so resolve against an empty
    // profile. Passing the profile would re-read the raw `[profile.{name}.alerts]` section and
    // ignore the higher-priority `autumn-{profile}.toml`.
    let merged = get_merged_toml_table_runtime(&normalized_profile, &selected_input);
    // Empty values are not filtered: a set-but-empty env var clears the destination, while an
    // unset one falls through to the TOML layers.
    let (_email_present, webhook) =
        resolve_alert_destination_from_sources(|key| std::env::var(key).ok(), Some(&merged), "");
    // The raw email, so the destination check can validate its syntax. A present env var
    // wins even when empty.
    let email = std::env::var("AUTUMN_ALERTS__EMAIL").unwrap_or_else(|_| {
        merged
            .get("alerts")
            .and_then(|a| a.get("email"))
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned()
    });
    // The raw webhook URL, so the destination check can name a non-absolute value.
    let webhook_url = std::env::var("AUTUMN_ALERTS__WEBHOOK_URL").unwrap_or_else(|_| {
        merged
            .get("alerts")
            .and_then(|a| a.get("webhook_url"))
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned()
    });
    (email, webhook, webhook_url)
}

/// Normalize a raw profile input to the canonical name the runtime config loader
/// uses, mirroring `autumn_web::config::normalize_profile_name`'s alias table
/// (`production`/`PROD` → `prod`, `development`/`DEV` → `dev`; custom names keep
/// their operator-specified spelling; blank stays blank). Kept in lock-step with
/// the runtime so doctor merges the same profile sources the app will boot with.
pub(super) fn normalize_alert_profile(selected_input: &str) -> String {
    match selected_input.trim().to_ascii_lowercase().as_str() {
        "prod" | "production" => "prod".to_owned(),
        "dev" | "development" => "dev".to_owned(),
        "" => String::new(),
        _ => selected_input.trim().to_owned(),
    }
}

/// Resolve whether an email and/or webhook alert destination is configured,
/// honouring layer precedence exactly as the runtime config merge does.
///
/// The highest-priority layer that is PRESENT wins, and an explicitly-empty
/// higher layer CLEARS the value rather than falling back to a lower one — so a
/// base `[alerts] email = "…"` cleared by `[profile.prod.alerts] email = ""`
/// (or an empty `AUTUMN_ALERTS__EMAIL`) correctly resolves as "no destination".
/// Layers, highest first: env var, `[profile.{profile}.alerts]`, base
/// `[alerts]`. Only a layer that omits the key entirely falls through.
///
/// A webhook counts as configured only when `webhook_url` resolves to a
/// non-empty ABSOLUTE http(s) URL AND `webhook_secret` resolves non-empty under
/// this precedence — mirroring the runtime, which never registers an unsigned
/// webhook channel and whose HTTP client cannot dispatch a relative URL — so a
/// webhook URL with a missing/cleared secret, or a non-absolute URL, is not a
/// destination.
///
/// Split out from [`resolve_alert_destination`] so the precedence logic is unit
/// testable without mutating process-global env/cwd state.
pub(super) fn resolve_alert_destination_from_sources<F>(
    env_var: F,
    table: Option<&toml::Table>,
    profile: &str,
) -> (bool, bool)
where
    F: Fn(&str) -> Option<String>,
{
    let profile_alerts = if profile.is_empty() {
        None
    } else {
        table
            .and_then(|t| t.get("profile"))
            .and_then(|v| v.get(profile))
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get("alerts"))
            .and_then(toml::Value::as_table)
    };
    let base_alerts = table
        .and_then(|t| t.get("alerts"))
        .and_then(toml::Value::as_table);

    // The first layer that sets the key wins, even with an empty value (an explicit clear).
    // Order: env var, `[profile.{profile}.alerts]`, base `[alerts]`.
    let resolve_value = |env_key: &str, key: &str| -> String {
        if let Some(val) = env_var(env_key) {
            return val;
        }
        if let Some(v) = profile_alerts
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_str)
        {
            return v.to_owned();
        }
        if let Some(v) = base_alerts
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_str)
        {
            return v.to_owned();
        }
        String::new()
    };
    let resolve =
        |env_key: &str, key: &str| -> bool { !resolve_value(env_key, key).trim().is_empty() };

    let email = resolve("AUTUMN_ALERTS__EMAIL", "email");
    // A webhook counts only with an absolute http(s) URL and a signing secret:
    // `alerts::install_from_config` registers no unsigned webhook channel, and
    // `http_client::Client::build_request` fails every POST to a relative URL.
    let webhook_url = resolve_value("AUTUMN_ALERTS__WEBHOOK_URL", "webhook_url");
    let webhook_secret = resolve("AUTUMN_ALERTS__WEBHOOK_SECRET", "webhook_secret");
    let webhook = is_absolute_http_url_doctor(webhook_url.trim()) && webhook_secret;
    (email, webhook)
}

/// Resolve the effective `[alerts] enabled` master switch, mirroring the runtime
/// config merge and the `AlertConfig::default().enabled` default of `true`.
///
/// The runtime's `alerts::install_from_config` returns before installing any
/// `Alerter` when `enabled` is false, so doctor must consult it: an
/// `enabled = false` prod config delivers NO operator alerts even with an
/// `email`/signed-`webhook` populated.
pub(super) fn resolve_alert_enabled() -> bool {
    // Same profile selection and merged table as `resolve_alert_destination`.
    let selected_input = std::env::var("AUTUMN_ENV")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("AUTUMN_PROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    let normalized_profile = normalize_alert_profile(&selected_input);
    // The merge flattens the active profile into the top-level `[alerts]`, so
    // resolve against an EMPTY profile (mirroring `resolve_alert_destination`).
    let merged = get_merged_toml_table_runtime(&normalized_profile, &selected_input);
    resolve_alert_enabled_from_sources(|key| std::env::var(key).ok(), Some(&merged), "")
}

/// Resolve the effective `[alerts] enabled` flag under the same layer precedence
/// the runtime config merge applies (env `AUTUMN_ALERTS__ENABLED` >
/// `[profile.{profile}.alerts].enabled` > base `[alerts].enabled`), defaulting to
/// `true` when unset — matching `AlertConfig::default().enabled`.
///
/// Env parsing mirrors the runtime's `parse_env_bool`: `true`/`1` enable,
/// `false`/`0` disable, and any other value is ignored (falls through to the
/// TOML layers). Split out from [`resolve_alert_enabled`] so the precedence is
/// unit-testable without mutating process-global env/cwd state.
pub(super) fn resolve_alert_enabled_from_sources<F>(
    env_var: F,
    table: Option<&toml::Table>,
    profile: &str,
) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    // Mirrors runtime `parse_env_bool`: a value other than true/false/1/0 falls through.
    if let Some(val) = env_var("AUTUMN_ALERTS__ENABLED") {
        match val.as_str() {
            "true" | "1" => return true,
            "false" | "0" => return false,
            _ => {}
        }
    }
    if !profile.is_empty()
        && let Some(v) = table
            .and_then(|t| t.get("profile"))
            .and_then(|v| v.get(profile))
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get("alerts"))
            .and_then(toml::Value::as_table)
            .and_then(|a| a.get("enabled"))
            .and_then(toml::Value::as_bool)
    {
        return v;
    }
    if let Some(v) = table
        .and_then(|t| t.get("alerts"))
        .and_then(toml::Value::as_table)
        .and_then(|a| a.get("enabled"))
        .and_then(toml::Value::as_bool)
    {
        return v;
    }
    // Unset everywhere: enabled, as in `AlertConfig::default()`.
    true
}

/// Resolve the effective native-transport config strings (`pagerduty_routing_key`,
/// `pagerduty_url`, `slack_webhook_url`, `discord_webhook_url`) the runtime boots
/// with (issue #1630), honouring the same env `>` merged-base precedence as
/// [`resolve_alert_destination`]: a PRESENT `AUTUMN_ALERTS__*` env var (even
/// empty) wins and is terminal; otherwise the merged top-level `[alerts]` value
/// is used (empty when unset). Returned as raw strings so
/// [`check_alert_transports_impl`] can both validate and name a bad value.
///
/// [`check_alert_transports_impl`]: super::alerts_mail::check_alert_transports_impl
pub(super) fn resolve_alert_transports() -> (String, String, String, String) {
    let selected_input = std::env::var("AUTUMN_ENV")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("AUTUMN_PROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    let normalized_profile = normalize_alert_profile(&selected_input);
    let merged = get_merged_toml_table_runtime(&normalized_profile, &selected_input);
    let read = |env_key: &str, key: &str| -> String {
        std::env::var(env_key).unwrap_or_else(|_| {
            merged
                .get("alerts")
                .and_then(|a| a.get(key))
                .and_then(toml::Value::as_str)
                .unwrap_or("")
                .to_owned()
        })
    };
    (
        read(
            "AUTUMN_ALERTS__PAGERDUTY_ROUTING_KEY",
            "pagerduty_routing_key",
        ),
        read("AUTUMN_ALERTS__PAGERDUTY_URL", "pagerduty_url"),
        read("AUTUMN_ALERTS__SLACK_WEBHOOK_URL", "slack_webhook_url"),
        read("AUTUMN_ALERTS__DISCORD_WEBHOOK_URL", "discord_webhook_url"),
    )
}

/// Whether any native alert transport (`PagerDuty` routing key, Slack or Discord
/// webhook URL) is configured — the SAME predicate the runtime's
/// `AlertConfig::has_destination` uses (non-empty after trim).
///
/// Counting this as a destination keeps doctor's `alert_destination` gate in
/// lock-step with the runtime, which registers a native channel (and so
/// `has_destination()`/`is_active()` return true) for a native-only config;
/// without it a valid `pagerduty_routing_key`-only production config would fail
/// `autumn doctor --strict` with a spurious "no operator alert destination".
pub(super) fn native_alert_transport_configured(
    pagerduty_routing_key: &str,
    slack_webhook_url: &str,
    discord_webhook_url: &str,
) -> bool {
    !pagerduty_routing_key.trim().is_empty()
        || !slack_webhook_url.trim().is_empty()
        || !discord_webhook_url.trim().is_empty()
}

/// Resolve the effective `[alerts] custom_channel` flag the same way the runtime
/// config merge and `AlertConfig::default().custom_channel` (default `false`)
/// do.
///
/// This is a doctor-only declaration: when true, the operator asserts they
/// register an alert channel in code via `AppBuilder::with_alert_channel`, so the
/// no-destination warning is suppressed. The runtime installs code-registered
/// channels regardless of this flag; it exists purely so `autumn doctor --strict`
/// can pass a validly-configured code-only alert setup.
pub(super) fn resolve_alert_custom_channel() -> bool {
    // Same profile selection and merged table as `resolve_alert_enabled`.
    let selected_input = std::env::var("AUTUMN_ENV")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("AUTUMN_PROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    let normalized_profile = normalize_alert_profile(&selected_input);
    // The merge flattens the active profile into the top-level `[alerts]`, so
    // resolve against an EMPTY profile (mirroring `resolve_alert_enabled`).
    let merged = get_merged_toml_table_runtime(&normalized_profile, &selected_input);
    resolve_alert_custom_channel_from_sources(|key| std::env::var(key).ok(), Some(&merged), "")
}

/// Resolve the effective `[alerts] custom_channel` flag under the same layer
/// precedence the runtime config merge applies (env
/// `AUTUMN_ALERTS__CUSTOM_CHANNEL` > `[profile.{profile}.alerts].custom_channel` >
/// base `[alerts].custom_channel`), defaulting to `false` when unset — matching
/// `AlertConfig::default().custom_channel`.
///
/// Env parsing mirrors the runtime's `parse_env_bool`: `true`/`1` enable,
/// `false`/`0` disable, and any other value is ignored (falls through to the TOML
/// layers). Split out from [`resolve_alert_custom_channel`] so the precedence is
/// unit-testable without mutating process-global env/cwd state.
pub(super) fn resolve_alert_custom_channel_from_sources<F>(
    env_var: F,
    table: Option<&toml::Table>,
    profile: &str,
) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    // Mirrors runtime `parse_env_bool`: a value other than true/false/1/0 falls through.
    if let Some(val) = env_var("AUTUMN_ALERTS__CUSTOM_CHANNEL") {
        match val.as_str() {
            "true" | "1" => return true,
            "false" | "0" => return false,
            _ => {}
        }
    }
    if !profile.is_empty()
        && let Some(v) = table
            .and_then(|t| t.get("profile"))
            .and_then(|v| v.get(profile))
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get("alerts"))
            .and_then(toml::Value::as_table)
            .and_then(|a| a.get("custom_channel"))
            .and_then(toml::Value::as_bool)
    {
        return v;
    }
    if let Some(v) = table
        .and_then(|t| t.get("alerts"))
        .and_then(toml::Value::as_table)
        .and_then(|a| a.get("custom_channel"))
        .and_then(toml::Value::as_bool)
    {
        return v;
    }
    // Unset everywhere: false, as in `AlertConfig::default()`.
    false
}

/// Resolve the RAW effective `[alerts] error_rate_threshold` (empty when unset)
/// against the same fully-merged config the runtime boots with, mirroring
/// [`resolve_alert_enabled`]'s profile selection and merged-table build.
///
/// The raw string (not a parsed number) is surfaced so
/// [`check_alert_error_rate_threshold_impl`] can both validate its range and name
/// a bad value in its warning. Env vars still take highest precedence.
///
/// [`check_alert_error_rate_threshold_impl`]: super::alerts_mail::check_alert_error_rate_threshold_impl
pub(super) fn resolve_alert_error_rate_threshold() -> String {
    let selected_input = std::env::var("AUTUMN_ENV")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("AUTUMN_PROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_default()
        .trim()
        .to_owned();
    let normalized_profile = normalize_alert_profile(&selected_input);
    // The merge flattens the active profile into the top-level `[alerts]`, so
    // resolve against an EMPTY profile (mirroring `resolve_alert_enabled`).
    let merged = get_merged_toml_table_runtime(&normalized_profile, &selected_input);
    resolve_alert_error_rate_threshold_from_sources(
        |key| std::env::var(key).ok(),
        Some(&merged),
        "",
    )
}

/// Resolve the RAW `[alerts] error_rate_threshold` under the same layer precedence
/// the runtime config merge applies (env `AUTUMN_ALERTS__ERROR_RATE_THRESHOLD` >
/// `[profile.{profile}.alerts].error_rate_threshold` > base
/// `[alerts].error_rate_threshold`), returning an empty string when unset — the
/// runtime then uses the default `0.05`.
///
/// The value is a TOML float in config files but a string via the env var, so it
/// is stringified regardless of its TOML scalar type (float/integer/string).
/// The highest-priority PRESENT layer wins; a present env var is terminal (even
/// empty, an explicit clear). Split out from [`resolve_alert_error_rate_threshold`]
/// so the precedence is unit-testable without mutating process-global env/cwd state.
pub(super) fn resolve_alert_error_rate_threshold_from_sources<F>(
    env_var: F,
    table: Option<&toml::Table>,
    profile: &str,
) -> String
where
    F: Fn(&str) -> Option<String>,
{
    // Stringify a TOML scalar so a float (`0.05`), an integer (`1`), or a string
    // value all resolve to a comparable raw representation.
    let stringify = |v: &toml::Value| -> Option<String> {
        match v {
            toml::Value::Float(f) => Some(f.to_string()),
            toml::Value::Integer(i) => Some(i.to_string()),
            toml::Value::String(s) => Some(s.clone()),
            _ => None,
        }
    };
    // A present env var wins, even when empty.
    if let Some(val) = env_var("AUTUMN_ALERTS__ERROR_RATE_THRESHOLD") {
        return val;
    }
    if !profile.is_empty()
        && let Some(v) = table
            .and_then(|t| t.get("profile"))
            .and_then(|v| v.get(profile))
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get("alerts"))
            .and_then(toml::Value::as_table)
            .and_then(|a| a.get("error_rate_threshold"))
            .and_then(stringify)
    {
        return v;
    }
    if let Some(v) = table
        .and_then(|t| t.get("alerts"))
        .and_then(toml::Value::as_table)
        .and_then(|a| a.get("error_rate_threshold"))
        .and_then(stringify)
    {
        return v;
    }
    // Unset everywhere: empty; the runtime uses its default of 0.05.
    String::new()
}

/// Resolve whether the active profile is production from the environment or
/// `autumn.toml`.
pub(super) fn resolve_is_production() -> bool {
    for var in ["AUTUMN_ENV", "AUTUMN_PROFILE"] {
        if let Ok(val) = std::env::var(var) {
            let v = val.trim().to_ascii_lowercase();
            if v == "prod" || v == "production" {
                return true;
            }
            if !v.is_empty() {
                return false;
            }
        }
    }
    false
}

/// Check whether Tailwind is enabled in `autumn.toml`.
///
/// Falls back to a heuristic: if `build.rs` exists the project is assumed to
/// use the Tailwind build pipeline.
pub(super) fn tailwind_enabled() -> bool {
    std::fs::read_to_string("autumn.toml")
        .ok()
        .and_then(|c| toml::from_str::<toml::Table>(&c).ok())
        .and_then(|t| t.get("tailwind").and_then(toml::Value::as_bool))
        .unwrap_or_else(|| std::path::Path::new("build.rs").exists())
}

pub(super) fn resolve_compression_enabled() -> bool {
    // Accept the same values as the runtime's `parse_env_bool`; anything else falls through.
    if let Ok(val) = std::env::var("AUTUMN_COMPRESSION__ENABLED") {
        match val.as_str() {
            "true" | "1" => return true,
            "false" | "0" => return false,
            _ => {}
        }
    }

    // An active profile's `[profile.<name>] compression.enabled` overrides the base value.
    let table = read_autumn_toml_table().unwrap_or_default();
    let profile = std::env::var("AUTUMN_ENV")
        .ok()
        .or_else(|| std::env::var("AUTUMN_PROFILE").ok())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    let parse_enabled = |root: &toml::Table| {
        root.get("compression")
            .and_then(|v| v.get("enabled"))
            .and_then(toml::Value::as_bool)
    };

    if !profile.is_empty()
        && let Some(enabled) = table
            .get("profile")
            .and_then(|v| v.get(&profile))
            .and_then(toml::Value::as_table)
            .and_then(parse_enabled)
    {
        return enabled;
    }

    parse_enabled(&table).unwrap_or(false)
}
