//! The actuator router and its route paths.

use super::endpoints::{circuitbreakers_endpoint, env_endpoint, health, info, metrics_endpoint};
#[cfg(feature = "db")]
use super::ops::derivations_endpoint;
#[cfg(feature = "graph")]
use super::ops::graph_endpoint;
use super::ops::{
    a11y_endpoint, configprops_endpoint, cost_endpoint, jobs_endpoint, logfile_endpoint,
    loggers_get, loggers_put, shadow_endpoint, tasks_endpoint,
};
#[cfg(feature = "gdpr")]
use super::ops::{capsules_export_endpoint, capsules_import_endpoint, capsules_verify_endpoint};
#[cfg(feature = "ws")]
use super::ops::{channels_endpoint, tasks_stream_endpoint};
#[cfg(feature = "http-client")]
use super::ops::{webhooks_dlq_endpoint, webhooks_replay_endpoint};
use super::prometheus::prometheus_endpoint;
use super::{ProvideActuatorState, ui_dashboard, ui_metrics, ui_tasks};

// ── Router builder ──────────────────────────────────────────────

pub fn normalize_actuator_prefix(prefix: &str) -> String {
    let trimmed = prefix.trim();
    if trimmed.is_empty() || trimmed == "/" {
        String::new()
    } else {
        let trimmed = trimmed.trim_end_matches('/');
        if trimmed.starts_with('/') {
            trimmed.to_owned()
        } else {
            format!("/{trimmed}")
        }
    }
}

pub fn actuator_route_glob(prefix: &str) -> String {
    let prefix = normalize_actuator_prefix(prefix);
    if prefix.is_empty() {
        "/*".to_owned()
    } else {
        format!("{prefix}/*")
    }
}

pub fn actuator_route_path(prefix: &str, suffix: &str) -> String {
    let prefix = normalize_actuator_prefix(prefix);
    if prefix.is_empty() {
        suffix.to_owned()
    } else {
        format!("{prefix}{suffix}")
    }
}

#[cfg(feature = "gdpr")]
/// The data-capsule routes (issue #1811). All are `POST` and sensitive.
pub(super) const CAPSULE_ROUTES: [&str; 3] =
    ["/capsules/export", "/capsules/import", "/capsules/verify"];

/// Which optional actuator endpoint groups are mounted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActuatorExposure {
    /// Mount the sensitive endpoints (env, loggers, tasks, jobs, ...).
    pub sensitive: bool,
    /// Mount the Prometheus scrape endpoint.
    pub prometheus: bool,
}

impl ActuatorExposure {
    /// Exposure from the `actuator` config section.
    pub const fn of(config: &crate::config::ActuatorConfig) -> Self {
        Self {
            sensitive: config.sensitive,
            prometheus: config.prometheus,
        }
    }
}

pub fn actuator_endpoint_paths(prefix: &str, exposure: ActuatorExposure) -> Vec<String> {
    let ActuatorExposure {
        sensitive,
        prometheus: prometheus_enabled,
    } = exposure;
    let mut paths = vec![
        actuator_route_path(prefix, "/health"),
        actuator_route_path(prefix, "/info"),
        actuator_route_path(prefix, "/metrics"),
        actuator_route_path(prefix, "/a11y"),
        actuator_route_path(prefix, "/ui"),
        actuator_route_path(prefix, "/ui/metrics"),
    ];

    if prometheus_enabled {
        paths.push(actuator_route_path(prefix, "/prometheus"));
    }

    if sensitive {
        paths.push(actuator_route_path(prefix, "/circuitbreakers"));
        paths.push(actuator_route_path(prefix, "/env"));
        paths.push(actuator_route_path(prefix, "/configprops"));
        paths.push(actuator_route_path(prefix, "/loggers"));
        paths.push(actuator_route_path(prefix, "/logfile"));
        paths.push(actuator_route_path(prefix, "/tasks"));
        paths.push(actuator_route_path(prefix, "/jobs"));
        paths.push(actuator_route_path(prefix, "/ui/tasks"));
        paths.push(actuator_route_path(prefix, "/shadow"));
        paths.push(actuator_route_path(prefix, "/cost"));
        #[cfg(feature = "graph")]
        paths.push(actuator_route_path(prefix, "/graph"));
        // POST-only, like `/webhooks/replay` below: listed so the startup
        // barrier lets them through.
        #[cfg(feature = "gdpr")]
        for suffix in CAPSULE_ROUTES {
            paths.push(actuator_route_path(prefix, suffix));
        }
        #[cfg(feature = "db")]
        {
            paths.push(actuator_route_path(prefix, "/derivations"));
        }
        #[cfg(feature = "system-info")]
        {
            paths.push(actuator_route_path(prefix, "/system"));
        }
        #[cfg(feature = "http-client")]
        {
            paths.push(actuator_route_path(prefix, "/webhooks/dlq"));
            // `/webhooks/replay` is POST-only, but the startup barrier seeds its allow-list from
            // this helper (`StartupBarrierState::from_config`): without it the POST mount would not
            // bypass the barrier. The GET route listing (`append_framework_routes`) excludes
            // mutating routes, so it shows no phantom GET.
            paths.push(actuator_route_path(prefix, "/webhooks/replay"));
        }
        #[cfg(feature = "ws")]
        {
            paths.push(actuator_route_path(prefix, "/channels"));
            paths.push(actuator_route_path(prefix, "/tasks/stream"));
        }
    }

    paths
}

/// Enumerate the actuator's mutating (non-`GET`) framework routes, gated to
/// match the mounts in [`actuator_router_with_prefix`].
///
/// Kept separate from [`actuator_endpoint_paths`] (which is `GET`-only and
/// paths-only) so the route listing can classify these with their real HTTP
/// method. Returns `(method, path)` pairs using the same
/// [`actuator_route_path`] helper as the mounting code so paths match
/// byte-for-byte.
pub fn actuator_mutating_routes(prefix: &str, sensitive: bool) -> Vec<(&'static str, String)> {
    let mut routes: Vec<(&'static str, String)> = Vec::new();

    if sensitive {
        routes.push(("PUT", actuator_route_path(prefix, "/loggers/{name}")));
        #[cfg(feature = "gdpr")]
        for suffix in CAPSULE_ROUTES {
            routes.push(("POST", actuator_route_path(prefix, suffix)));
        }
        #[cfg(feature = "http-client")]
        {
            routes.push(("POST", actuator_route_path(prefix, "/webhooks/replay")));
        }
    }

    routes
}

/// Build the actuator router with profile-aware endpoint exposure.
///
/// In dev mode (or when `actuator.sensitive = true`), all endpoints are
/// exposed. In prod mode, only health, info, and metrics are available.
///
/// The Prometheus scrape endpoint is mounted unconditionally here (independent
/// of `sensitive`). The framework router mounts the actuator from configuration
/// and gates `/actuator/prometheus` on the `actuator.prometheus` flag.
pub fn actuator_router<S: ProvideActuatorState + Send + Sync + Clone + 'static>(
    sensitive: bool,
) -> axum::Router<S> {
    actuator_router_with_prefix(
        "/actuator",
        ActuatorExposure {
            sensitive,
            prometheus: true,
        },
    )
}

/// Build the actuator router at a configured prefix.
///
/// This is the prefix-aware variant used by the framework router.
///
/// `exposure.prometheus` controls the `/actuator/prometheus` scrape endpoint
/// independently of `sensitive`, so platform metrics scraping can be exposed
/// without also exposing sensitive actuator surfaces.
#[allow(clippy::too_many_lines)]
pub fn actuator_router_with_prefix<S: ProvideActuatorState + Send + Sync + Clone + 'static>(
    prefix: &str,
    exposure: ActuatorExposure,
) -> axum::Router<S> {
    let ActuatorExposure {
        sensitive,
        prometheus: prometheus_enabled,
    } = exposure;
    let mut router = axum::Router::new()
        .route(
            &actuator_route_path(prefix, "/health"),
            axum::routing::get(health::<S>),
        )
        .route(
            &actuator_route_path(prefix, "/info"),
            axum::routing::get(info::<S>),
        )
        .route(
            &actuator_route_path(prefix, "/metrics"),
            axum::routing::get(metrics_endpoint::<S>),
        )
        .route(
            &actuator_route_path(prefix, "/a11y"),
            axum::routing::get(a11y_endpoint::<S>),
        );

    if prometheus_enabled {
        router = router.route(
            &actuator_route_path(prefix, "/prometheus"),
            axum::routing::get(prometheus_endpoint::<S>),
        );
    }

    if sensitive {
        router = router
            .route(
                &actuator_route_path(prefix, "/circuitbreakers"),
                axum::routing::get(circuitbreakers_endpoint::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/env"),
                axum::routing::get(env_endpoint::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/configprops"),
                axum::routing::get(configprops_endpoint::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/loggers"),
                axum::routing::get(loggers_get::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/loggers/{name}"),
                axum::routing::put(loggers_put::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/logfile"),
                axum::routing::get(logfile_endpoint::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/tasks"),
                axum::routing::get(tasks_endpoint::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/jobs"),
                axum::routing::get(jobs_endpoint::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/ui/tasks"),
                axum::routing::get(ui_tasks::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/shadow"),
                axum::routing::get(shadow_endpoint::<S>),
            )
            .route(
                &actuator_route_path(prefix, "/cost"),
                axum::routing::get(cost_endpoint::<S>),
            );
        #[cfg(feature = "graph")]
        {
            router = router.route(
                &actuator_route_path(prefix, "/graph"),
                axum::routing::get(graph_endpoint::<S>),
            );
        }
        #[cfg(feature = "gdpr")]
        {
            router = router
                .route(
                    &actuator_route_path(prefix, "/capsules/export"),
                    axum::routing::post(capsules_export_endpoint::<S>),
                )
                .route(
                    &actuator_route_path(prefix, "/capsules/import"),
                    axum::routing::post(capsules_import_endpoint::<S>),
                )
                .route(
                    &actuator_route_path(prefix, "/capsules/verify"),
                    axum::routing::post(capsules_verify_endpoint::<S>),
                );
        }
        #[cfg(feature = "db")]
        {
            router = router.route(
                &actuator_route_path(prefix, "/derivations"),
                axum::routing::get(derivations_endpoint::<S>),
            );
        }
        #[cfg(feature = "http-client")]
        {
            router = router
                .route(
                    &actuator_route_path(prefix, "/webhooks/dlq"),
                    axum::routing::get(webhooks_dlq_endpoint::<S>),
                )
                .route(
                    &actuator_route_path(prefix, "/webhooks/replay"),
                    axum::routing::post(webhooks_replay_endpoint::<S>),
                );
        }

        #[cfg(feature = "system-info")]
        {
            router = router.route(
                &actuator_route_path(prefix, "/system"),
                axum::routing::get(crate::system_info::system_info_handler),
            );
        }

        #[cfg(feature = "ws")]
        {
            router = router
                .route(
                    &actuator_route_path(prefix, "/channels"),
                    axum::routing::get(channels_endpoint::<S>),
                )
                .route(
                    &actuator_route_path(prefix, "/tasks/stream"),
                    axum::routing::get(tasks_stream_endpoint::<S>)
                        .connect(tasks_stream_endpoint::<S>),
                );
        }
    }

    // The UI is mounted whether or not sensitive endpoints are, like metrics.
    router
        .route(
            &actuator_route_path(prefix, "/ui"),
            axum::routing::get(ui_dashboard),
        )
        .route(
            &actuator_route_path(prefix, "/ui/metrics"),
            axum::routing::get(ui_metrics::<S>),
        )
}
