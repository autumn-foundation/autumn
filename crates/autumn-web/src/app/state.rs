//! App state construction and the startup banner.

use std::sync::Arc;

use crate::config::AutumnConfig;
use crate::route::Route;
use crate::state::AppState;

use super::ScopedGroup;
#[cfg(feature = "db")]
use super::database::install_role_pools;

/// Publish the builder's story gallery (if any) as the [`StoryRegistry`]
/// (`crate::stories::StoryRegistry`) `AppState` extension read by the
/// `/_stories` handlers. Shared by the `run()` and build/SSG
/// state-construction paths so the two stay in lockstep.
#[cfg(feature = "maud")]
pub(super) fn install_story_registry(
    state: &AppState,
    story_gallery: Option<crate::stories::StoryGallery>,
) {
    if let Some(gallery) = story_gallery {
        state.insert_extension(gallery.into_registry());
    }
}

pub(super) fn build_state(
    config: &AutumnConfig,
    #[cfg(feature = "db")] database_topology: Option<&crate::db::DatabaseTopology>,
    #[cfg(feature = "db")] shards: Option<crate::sharding::ShardSet>,
    #[cfg(feature = "ws")] channels_backend: Option<Arc<dyn crate::channels::ChannelsBackend>>,
) -> AppState {
    let probes = crate::probe::ProbeState::pending_startup();
    #[cfg(feature = "ws")]
    let channels = channels_backend.map_or_else(
        || {
            crate::channels::Channels::from_config(
                &config.channels,
                probes.shutdown_signal().child_token(),
            )
            .unwrap_or_else(|error| {
                tracing::error!(error = %error, "Failed to configure channels backend");
                std::process::exit(1);
            })
        },
        crate::channels::Channels::with_shared_backend,
    );

    // One tracker, shared with the collaboration hub: a hub built on a second
    // `Presence` would report a participant list that disagrees with
    // `state.presence()` (#1806).
    #[cfg(feature = "presence")]
    let presence = crate::presence::Presence::new(channels.clone());

    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        extensions: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
        #[cfg(feature = "db")]
        pool: database_topology.map(|topology| topology.primary().clone()),
        #[cfg(feature = "db")]
        replica_pool: database_topology.and_then(|topology| topology.replica().cloned()),
        #[cfg(feature = "db")]
        shards,
        #[cfg(all(feature = "db", feature = "reporting"))]
        db_capture_gap: database_topology
            .and_then(|topology| topology.capture_gap().map(std::sync::Arc::from)),
        profile: config.profile.as_deref().map(Arc::from),
        // The loaders reject an undeclared role. Only a hand-built config gets
        // here with one, and it must not boot as another role.
        role: config.resolve_role().unwrap_or_else(|error| {
            tracing::error!(error = %error, "refusing to start: the process role does not resolve");
            std::process::exit(1);
        }),
        started_at: crate::time::monotonic_now(),
        health_detailed: config.health.detailed,
        probes,
        metrics: crate::middleware::MetricsCollector::new(),
        log_levels: crate::actuator::LogLevels::new(&config.log.level),
        task_registry: crate::actuator::TaskRegistry::new(),
        job_registry: crate::actuator::JobRegistry::new(),
        config_props: crate::actuator::ConfigProperties::from_config(config),
        metrics_source_registry: crate::actuator::MetricsSourceRegistry::new(),
        health_indicator_registry: crate::actuator::HealthIndicatorRegistry::new(),
        #[cfg(all(feature = "collab", feature = "presence"))]
        collab: crate::collab::CollabHub::new(channels.clone(), presence.clone()),
        #[cfg(feature = "presence")]
        presence,
        #[cfg(feature = "ws")]
        channels,
        policy_registry: crate::authorization::PolicyRegistry::default(),
        forbidden_response: config.security.forbidden_response,
        auth_session_key: Arc::from(config.auth.session_key.as_str()),
        shared_cache: None,
        clock: std::sync::Arc::new(crate::time::SystemClock),
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        app_id: AppState::next_app_id(),
    });
    state.apply_health_config(&config.health);
    #[cfg(feature = "db")]
    if state.replica_pool.is_some() {
        state
            .probes()
            .configure_replica_dependency(config.database.replica_fallback);
        state.probes().configure_replica_max_lag(
            config
                .database
                .replica_max_lag_ms
                .filter(|ms| *ms > 0)
                .map(std::time::Duration::from_millis),
        );
    }
    // Surface every shard in /ready and /actuator/health as a
    // `db:shard:<name>` component (replica readiness refresh + pool stats).
    #[cfg(feature = "db")]
    if let Some(set) = state.shards() {
        crate::sharding::register_shard_health_indicators(
            set,
            &state.health_indicator_registry,
            config.health.ping_timeout(),
        );
    }
    #[cfg(feature = "db")]
    install_role_pools(&state, config);
    state.insert_extension(config.clone());
    state.insert_extension(crate::step_up::StepUpGlobalConfig {
        default_max_age_secs: config.auth.step_up.default_max_age_secs,
    });
    #[cfg(feature = "http-client")]
    state.insert_extension(crate::http_client::SharedReqwestClient {
        client: crate::http_client::Client::build_inner(&config.http.client),
        timeout_secs: config.http.client.timeout_secs,
    });
    #[cfg(feature = "http-client")]
    crate::http_client::install_shared_throttle(&state, &config.http.client);
    state
}

/// Build the route listing string for the transparency log.
pub(super) fn format_route_lines(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    for route in routes {
        let _ = write!(
            out,
            "\n    {} {:<8} -> {}",
            route.path, route.method, route.name
        );
    }
    for group in scoped_groups {
        for route in &group.routes {
            let _ = write!(
                out,
                "\n    {}{} {:<8} -> {} (scoped)",
                group.prefix, route.path, route.method, route.name
            );
        }
    }
    let mut probe_paths = std::collections::HashSet::new();
    for (path, name) in [
        (config.health.live_path.as_str(), "live"),
        (config.health.ready_path.as_str(), "ready"),
        (config.health.startup_path.as_str(), "startup"),
        (config.health.path.as_str(), "health"),
    ] {
        if probe_paths.insert(path) {
            let _ = write!(out, "\n    {} {:<8} -> {}", path, "GET", name);
        }
    }
    let _ = write!(
        out,
        "\n    {} {:<8} -> actuator",
        crate::actuator::actuator_route_glob(&config.actuator.prefix),
        "GET"
    );
    #[cfg(feature = "htmx")]
    {
        out.push_str("\n    /static/js/htmx.min.js GET -> htmx");
        out.push_str("\n    /static/js/autumn-htmx-csrf.js GET -> htmx csrf");
    }
    out
}

/// Build the scheduled task listing string. Returns `None` if there are no tasks.
pub(super) fn format_task_lines(tasks: &[crate::task::TaskInfo]) -> Option<String> {
    use std::fmt::Write as _;

    if tasks.is_empty() {
        return None;
    }

    let mut out = String::new();
    for task in tasks {
        let schedule = task.schedule.to_string();
        let _ = write!(out, "\n    {} ({schedule})", task.name);
    }
    Some(out)
}

/// Build the active middleware listing string.
pub(super) fn format_middleware_list(config: &AutumnConfig) -> String {
    let mut items = vec![
        "RequestId",
        "SecurityHeaders",
        "Session (in-memory)",
        "ErrorPages",
    ];
    if !config.cors.allowed_origins.is_empty() {
        items.push("CORS");
    }
    if config.security.csrf.enabled {
        items.push("CSRF");
    }
    items.push("Metrics");
    items.join(", ")
}

/// Mask a database URL for safe logging in the startup summary.
///
/// Delegates to the shared redactor ([`crate::db_url::redact_target`]), which
/// also covers the shapes this function's own `Url::password()` check never saw
/// — a `?password=` query parameter, a libpq keyword/value string, a `SQLite`
/// target with userinfo.
pub(super) fn mask_database_url(url: &str, pool_size: usize) -> String {
    format!(
        "{} (pool_size={pool_size})",
        crate::db_url::redact_target(url)
    )
}

/// Build the configuration summary string.
pub(super) fn format_config_summary(config: &AutumnConfig) -> String {
    let profile = config.profile.as_deref().unwrap_or("none");
    let db_status = config.database.effective_primary_url().map_or_else(
        || "not configured".to_owned(),
        |url| {
            let primary = mask_database_url(url, config.database.effective_primary_pool_size());
            if config.database.replica_url.is_some() {
                format!(
                    "primary={primary}, replica=configured (pool_size={})",
                    config.database.effective_replica_pool_size()
                )
            } else {
                primary
            }
        },
    );
    let telemetry_status = if config.telemetry.enabled {
        let endpoint = config
            .telemetry
            .otlp_endpoint
            .as_deref()
            .unwrap_or("<missing endpoint>");
        format!("{:?} -> {endpoint}", config.telemetry.protocol)
    } else {
        "disabled".to_owned()
    };
    format!(
        "\
        \n    profile:    {profile}\
        \n    server:     {}:{}\
        \n    database:   {db_status}\
        \n    log_level:  {}\
        \n    log_format: {:?}\
        \n    telemetry:  {telemetry_status}\
        \n    health:     {} (detailed={})\
        \n    actuator:   sensitive={}\
        \n    shutdown:   prestop={}s drain={}s",
        config.server.host,
        config.server.port,
        config.log.level,
        config.log.format,
        config.health.path,
        config.health.detailed,
        config.actuator.sensitive,
        config.server.prestop_grace_secs,
        config.server.shutdown_timeout_secs,
    )
}

/// Resolve a project-relative subdirectory (e.g. `"dist"` or `"static"`)
/// against `AUTUMN_MANIFEST_DIR` if set, otherwise use it as-is.
pub fn project_dir(subdir: &str, env: &dyn crate::config::Env) -> std::path::PathBuf {
    env.var("AUTUMN_MANIFEST_DIR").map_or_else(
        |_| std::path::PathBuf::from(subdir),
        |d| std::path::PathBuf::from(d).join(subdir),
    )
}
