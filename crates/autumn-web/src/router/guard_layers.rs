//! Maintenance, load-shed, fault-injection and shadow layers.

#[cfg(feature = "http-client")]
use std::sync::Arc;

use crate::config::AutumnConfig;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

/// Exact-match health/probe paths that must always bypass admission-style
/// gates (maintenance mode, the startup barrier, load shedding): the
/// compat health endpoint plus the `/live`, `/ready`, `/startup` lifecycle
/// probes and the actuator's own `/health` alias. Callers additionally
/// exempt the whole actuator prefix (`with_health_prefix`), since these
/// gates are keyed on exact paths, not prefixes.
pub(super) fn probe_bypass_paths(config: &AutumnConfig) -> Vec<String> {
    vec![
        config.health.path.clone(),
        config.health.live_path.clone(),
        config.health.ready_path.clone(),
        config.health.startup_path.clone(),
        crate::actuator::actuator_route_path(&config.actuator.prefix, "/health"),
    ]
}

/// Build the [`MaintenanceLayer`](crate::middleware::maintenance::MaintenanceLayer)
/// from config + state, with the health/probe paths that always bypass the gate.
///
/// Shared by [`apply_middleware`] (direct routes) and the late-mounted `/mcp`
/// envelope so both return the documented `503` identically when maintenance
/// mode is active — the `/mcp` router is merged after `apply_middleware`, so
/// without an explicit layer its `initialize`/`tools/list` would keep serving
/// the catalog during maintenance.
pub(super) fn build_maintenance_layer(
    config: &AutumnConfig,
    state: &AppState,
) -> crate::middleware::maintenance::MaintenanceLayer {
    let maintenance_state = state
        .extension::<crate::maintenance::MaintenanceState>()
        .map(|s| (*s).clone())
        .unwrap_or_default();
    crate::middleware::maintenance::MaintenanceLayer::new(maintenance_state)
        .with_health_prefix(config.actuator.prefix.clone())
        .with_probe_paths(probe_bypass_paths(config))
}

/// Build the admission-control ([`LoadShedLayer`](crate::middleware::LoadShedLayer))
/// layer from config, or `None` when `server.max_concurrent_requests` is unset
/// or `0` — the default, preserving today's unlimited behavior with effectively
/// zero overhead. In [`apply_middleware`] the `None` case goes through
/// `tower::util::option_layer`, contributing an `Either` branch that forwards
/// straight to the inner service: no allocation, no `Route` box, no nesting
/// level. The `/mcp` envelope still installs nothing at all.
///
/// Reuses the same probe/actuator bypass list as [`build_maintenance_layer`]
/// so health/liveness/readiness probes are never shed under load (#1006).
///
/// With `server.admission.mode = "adaptive"` the layer is always installed.
/// The static ceiling, if any, is the default `max_limit` (#3068).
pub(super) fn build_load_shed_layer(
    config: &AutumnConfig,
    state: &AppState,
) -> Option<crate::middleware::LoadShedLayer> {
    // Hand-set, from the capacity contract (#1733), or the profile default (#3057). Any contract
    // problem falls back to the profile default, never lower, so a stale or missing lockfile
    // cannot shed every request.
    let resolved = crate::capacity::resolve_configured_admission_limit_for_profile(
        config.server.max_concurrent_requests,
        config.server.capacity_contract.as_deref(),
        config.profile_admission_default(),
        config.profile.as_deref(),
    );
    let admission = &config.server.admission;
    let shares = admission.partition_shares().unwrap_or_else(|error| {
        // `AutumnConfig::validate` rejects this at boot; keep a router built
        // without it working.
        tracing::warn!(%error, "invalid server.admission.partitions; using the defaults");
        crate::admission::PartitionShares::default()
    });
    if admission.mode == crate::config::AdmissionMode::Adaptive {
        match crate::admission::AdaptiveLimiter::from_config(admission, resolved.limit()) {
            Ok(limiter) => {
                tracing::info!(
                    algorithm = ?admission.algorithm,
                    initial_limit = limiter.limit(),
                    "admission control uses an adaptive limit"
                );
                return Some(finish_load_shed_layer(
                    crate::middleware::LoadShedLayer::adaptive(limiter, state.metrics.clone()),
                    shares,
                    config,
                ));
            }
            Err(error) => tracing::warn!(
                %error,
                "invalid server.admission limits; using the static ceiling"
            ),
        }
    }
    let limit = resolved.limit()?;
    match resolved {
        crate::capacity::AdmissionLimit::Contract(_) => tracing::info!(
            limit,
            source = resolved.source(),
            contract = config
                .server
                .capacity_contract
                .as_deref()
                .unwrap_or_default(),
            "admission control sourced from the committed capacity contract"
        ),
        crate::capacity::AdmissionLimit::ProfileDefault(_) => tracing::info!(
            limit,
            source = resolved.source(),
            "admission control uses the profile default ceiling; set \
             server.max_concurrent_requests to tune it, or 0 to turn it off"
        ),
        _ => {}
    }
    // CORS is mirrored onto a shed 503: this layer sits outside `CorsLayer` on direct routes, so a
    // cross-origin client would otherwise see an opaque CORS failure. Redundant inside `/mcp`'s
    // own `CorsLayer`.
    Some(finish_load_shed_layer(
        crate::middleware::LoadShedLayer::new(limit, state.metrics.clone()),
        shares,
        config,
    ))
}

/// Add the partitions, probe exemptions and CORS mirroring that both
/// admission modes share.
pub(super) fn finish_load_shed_layer(
    layer: crate::middleware::LoadShedLayer,
    shares: crate::admission::PartitionShares,
    config: &AutumnConfig,
) -> crate::middleware::LoadShedLayer {
    let cors =
        (!config.cors.allowed_origins.is_empty()).then(|| std::sync::Arc::new(config.cors.clone()));
    layer
        .with_partitions(shares)
        .with_health_prefix(config.actuator.prefix.clone())
        .with_probe_paths(probe_bypass_paths(config))
        .with_cors(cors)
}

/// Build the shadow-mirroring layer, or `None` when `[shadow]` is off.
///
/// Also installs the [`ShadowHandle`](crate::shadow::ShadowHandle) into the
/// app state's runtime extension map, which is what
/// `{actuator-prefix}/shadow` reads. A replica with mirroring off installs
/// nothing and that endpoint reports a disabled mirror.
///
/// The clock and entropy source are taken from the app state rather than read
/// ambiently, so a [`#[sim_test]`](crate::sim_test) controls both the sampling
/// decision and the recorded timestamps.
/// Paths that fault injection never faults: the probes and the actuator.
pub(super) fn fault_injection_exempt_paths(config: &AutumnConfig) -> Vec<String> {
    let mut paths = probe_bypass_paths(config);
    paths.extend(crate::actuator::actuator_endpoint_paths(
        &config.actuator.prefix,
        config.actuator.sensitive,
        config.actuator.prometheus,
    ));
    paths
}

/// Install both fault injection layers again outside the static-first
/// middleware (the SSG/ISG path), on the injector that `apply_middleware`
/// built. A cached page is outside the request timeout, so the route layer
/// caps injected latency at it.
pub(super) fn install_outer_fault_injection(
    router: axum::Router<AppState>,
    config: &AutumnConfig,
    state: &AppState,
) -> axum::Router<AppState> {
    let Some(handle) = state.extension::<crate::fault_injection::FaultInjection>() else {
        return router;
    };
    let deadline = config
        .server
        .timeouts
        .request_timeout_ms
        .filter(|ms| *ms > 0)
        .map(std::time::Duration::from_millis);
    router.layer(handle.layers(deadline))
}

pub(super) fn build_shadow_layer(
    config: &AutumnConfig,
    state: &AppState,
) -> Option<crate::shadow::ShadowMirrorLayer> {
    if !config.shadow.is_active() {
        return None;
    }
    let target_base = config.shadow.target_base()?.to_owned();

    // Without `http-client` there is nothing to dial the candidate with.
    #[cfg(not(feature = "http-client"))]
    {
        tracing::warn!(
            "[shadow] enabled but this build has no `http-client` feature; \
             traffic mirroring is inactive"
        );
        // An inactive handle lets the actuator tell "configured but cannot mirror" apart from
        // "never configured".
        state.insert_extension(crate::shadow::ShadowHandle::inactive(target_base));
        return None;
    }

    #[cfg(feature = "http-client")]
    {
        let timeout = std::time::Duration::from_millis(config.shadow.timeout_ms);
        let transport = match crate::shadow::transport::HttpShadowTransport::new(
            timeout,
            config.shadow.max_body_bytes,
        ) {
            Ok(transport) => std::sync::Arc::new(transport),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "[shadow] could not build the mirroring HTTP client; traffic mirroring \
                     is inactive"
                );
                return None;
            }
        };

        let registry = crate::shadow::ShadowRegistry::new(config.shadow.max_records);
        state.insert_extension(crate::shadow::ShadowHandle {
            registry: registry.clone(),
            enabled: true,
            target: Some(target_base.clone()),
        });

        // Recorded divergence samples are redacted with the same list as the access log.
        let mut filter_parameters = config.log.filter_parameters.clone();
        filter_parameters.extend(crate::encryption::registered_encrypted_column_names());
        filter_parameters.extend(crate::confidential::registered_confidential_column_names());
        let filter = Arc::new(crate::log::filter::ParameterFilter::new(
            &filter_parameters,
            &config.log.unfilter_parameters,
        ));

        // Exempt the actuator's mounted paths, not just its prefix: with `prefix = "/"` no prefix
        // test separates them from app routes, and mirroring a `/metrics` poll would add load and
        // false divergences from a per-replica payload.
        let mut exempt_paths = probe_bypass_paths(config);
        exempt_paths.extend(crate::actuator::actuator_endpoint_paths(
            &config.actuator.prefix,
            config.actuator.sensitive,
            config.actuator.prometheus,
        ));

        let selector = crate::shadow::MirrorSelector::new(
            config.shadow.sample_rate,
            &config.shadow.routes,
            &config.actuator.prefix,
            &exempt_paths,
        );

        tracing::info!(
            target = %target_base,
            sample_rate = config.shadow.sample_rate,
            routes = ?config.shadow.routes,
            "Shadow traffic mirroring enabled (GET/HEAD only)"
        );

        Some(crate::shadow::ShadowMirrorLayer::new(
            crate::shadow::MirrorSettings {
                target_base,
                timeout,
                max_in_flight: config.shadow.max_in_flight,
                max_body_bytes: config.shadow.max_body_bytes,
                max_sample_bytes: config.shadow.max_sample_bytes,
            },
            selector,
            registry,
            transport,
            filter,
            state.entropy_arc(),
            state.clock_arc(),
        ))
    }
}
