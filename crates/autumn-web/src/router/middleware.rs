//! The ingress middleware stack.

use std::sync::Arc;

use crate::config::AutumnConfig;
#[cfg(feature = "maud")]
use crate::error_pages::{self, SharedRenderer};
use crate::middleware::RequestIdLayer;
use crate::middleware::exception_filter::{
    ExceptionFilter, ExceptionFilterLayer, ProblemDetailsFilter,
};
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::aeo::aeo_x402_layer;
use super::compression::compression_predicate;
use super::error::RouterBuildError;
use super::guard_layers::{
    build_maintenance_layer, build_shadow_layer, fault_injection_exempt_paths,
};
use super::ingress_layers::{
    build_bot_protection_layer, build_client_cert_requirement_layer, build_csrf_layer,
    build_ingress_cors_layer, build_rate_limit_layers, build_submit_token_layer,
    build_trusted_proxies_layer, build_upload_layers, populate_rate_limit_principal,
};
use super::registered_layers::{ComposedRegisteredLayers, NormalizeBodyLayer};
use super::timeout::{RequestTimeoutLayer, RouteTimeoutTable, build_request_timeout_settings};
use super::trusted_host::{TrustedHostLayer, TrustedHostPolicy};

#[allow(
    clippy::cognitive_complexity,
    clippy::too_many_lines,
    clippy::too_many_arguments
)]
pub(super) fn apply_middleware(
    mut router: axum::Router<AppState>,
    config: &AutumnConfig,
    state: &AppState,
    exception_filters: Vec<Arc<dyn ExceptionFilter>>,
    custom_layers: Vec<crate::app::CustomLayerRegistration>,
    #[cfg(feature = "maud")] error_page_renderer: Option<SharedRenderer>,
    session_store: Option<Arc<dyn crate::session::BoxedSessionStore>>,
    route_timeouts: RouteTimeoutTable,
    // Sets the `Criticality` extension and task-local (#3068). Passive when no
    // route sets a criticality and the header is not trusted.
    criticality_layer: crate::middleware::criticality::CriticalityLayer,
    // Built by the caller and shared with the `/mcp` envelope, so both admit against one
    // in-flight counter. A second `LoadShedLayer` here would give `/mcp` a counter that never
    // sheds.
    load_shed_layer: Option<crate::middleware::LoadShedLayer>,
    // SSG/ISG path: the caller installs the shadow layer outside the static-first middleware, so
    // cache hits are mirrored too. A second one here would mirror dynamic misses twice.
    defer_shadow: bool,
) -> Result<axum::Router<AppState>, RouterBuildError> {
    // Register the fallback before global middleware, so unmatched routes still pass through rate
    // limiting, CSRF, CORS, etc. It also serves the AEO documents (`/llms.txt`, `/.well-known/*`)
    // and, with `plugin-sandbox`, plugins mounted at runtime (#2433). An application route wins
    // over both; a mounted plugin wins over a document.
    let aeo_site = state.extension::<crate::aeo::AeoSite>();
    let fallback_site = aeo_site.clone();
    router = router.fallback(
        move |axum::extract::State(app): axum::extract::State<AppState>,
              req: axum::extract::Request| {
            let site = fallback_site.clone();
            async move {
                #[cfg(feature = "plugin-sandbox")]
                if app
                    .extension::<crate::plugin_sandbox::PluginMounts>()
                    .is_some_and(|mounts| mounts.owns(req.uri().path()))
                {
                    return crate::plugin_sandbox::mounts_fallback(axum::extract::State(app), req)
                        .await;
                }
                #[cfg(feature = "webmcp")]
                if let Some(res) = crate::webmcp::serve_manifest(
                    app.extension::<crate::webmcp::WebMcpManifest>(),
                    &req,
                ) {
                    return res;
                }
                #[cfg(not(feature = "plugin-sandbox"))]
                let _ = app;
                match crate::aeo::serve_document(site, &req) {
                    Some(res) => res,
                    None => {
                        crate::middleware::error_page_filter::fallback_404_handler(
                            req.method().clone(),
                            req.uri().clone(),
                        )
                        .await
                    }
                }
            }
        },
    );

    // Resolve signing keys once; shared across session and CSRF layers.
    let is_production = matches!(config.profile.as_deref(), Some("prod" | "production"));
    let signing_keys = std::sync::Arc::new(crate::security::config::resolve_signing_keys(
        &config.security.signing_secret,
    ));
    // Only with a configured secret, or in production, where fail-fast guarantees one. Without a
    // secret in dev the key is ephemeral per process.
    let signing_keys_opt: Option<std::sync::Arc<crate::security::config::ResolvedSigningKeys>> =
        if config.security.signing_secret.secret.is_some() || is_production {
            Some(signing_keys)
        } else {
            None
        };

    // ── How the ingress stack is assembled ──────────────────────────────────
    //
    // Each `Router::layer` call re-boxes the downstream stack (`Route::new` is a
    // `BoxCloneSyncService`) and `Route::call` deep-clones everything beneath it, so N calls cost
    // `13 + N(N+1)/2 + 2N` allocations per request; one call costs a flat 16 for any N (#2193).
    // The layers below are therefore composed into tuples and applied in one call.
    //
    // ⚠ A `tower-layer` tuple puts its FIRST element outermost, so each tuple reads in ingress
    // order. Repeated `Router::layer` calls are the opposite (the LAST is outermost): reverse the
    // order when moving a layer between the two forms. Getting it backwards still compiles.
    //
    // Tuples implement `Layer` up to 16 elements; past that, nest a sub-tuple as one element.
    //
    // `option_layer` maps `None` to an `Either` arm that forwards to the inner service: a
    // disabled layer costs one branch per call, with no allocation or nesting level.

    // Innermost group: from the handler out to the user layers. Listed OUTERMOST FIRST.
    // The fallible builders run first (this one and `build_session_layer`): the infallible ones
    // have side effects (logs, a lazy Redis connection) that must not run before a fail-fast `Err`.
    let submit_token_layer = build_submit_token_layer(config, state, is_production)?;
    let (body_limit, upload_config) = build_upload_layers(config);
    let trusted_host_policy = TrustedHostPolicy::from_config_with_state(config, state);
    let (rate_limit_layer, rate_limit_principal_keying) = build_rate_limit_layers(config, state);
    // Staging fault injection (#3071); `build` has no side effects. The scope layer is outside the
    // exception filters and the session layer, so the session store is in scope and the stop
    // condition sees the final status. The route layer is innermost in `inner_stack`: after rate
    // limiting and load shedding, so the timeout, access log and reporting see a real fault.
    // On the SSG/ISG path `install_outer_fault_injection` adds both again outside the static-first
    // middleware, on the same injector; the inner ones stay for the MCP dispatch clone. A request
    // keeps the first scope, so route faults roll once.
    let fault_injection = crate::fault_injection::build(
        config,
        state,
        fault_injection_exempt_paths(config),
        &route_timeouts,
    );
    let (fault_scope_layer, fault_route_layer, fault_handle) = match fault_injection {
        Some((scope, route, handle)) => (Some(scope), Some(route), Some(handle)),
        None => (None, None, None),
    };

    let inner_stack = (
        // Read by `Multipart` for per-file limits and allowed MIME types.
        axum::Extension(upload_config),
        body_limit,
        crate::webhook::WebhookReplayCleanupLayer,
        // Criticality (#3068) is outer to load shedding, which reads the extension it sets. Always
        // installed, since an outer user layer can set the class.
        criticality_layer,
        // Load shedding (#1006) is outer to maintenance, so the cheap in-flight check runs first.
        tower::util::option_layer(load_shed_layer),
        build_maintenance_layer(config, state),
        // Sets `RateLimitPrincipal`, so it must be outside the limiter that keys on it.
        tower::util::option_layer(rate_limit_principal_keying.then(|| {
            axum::middleware::from_fn_with_state(state.clone(), populate_rate_limit_principal)
        })),
        tower::util::option_layer(rate_limit_layer),
        // `MethodOverrideLayer` at the `axum::serve` boundary stamps a `MethodOverrideRejection`;
        // this turns it into a `400`/`413` that flows through the rest of the response stack.
        // Outside CSRF, so the rejection is not masked by a missing-token `403`.
        crate::middleware::method_override::MethodOverrideRejectionLayer,
        // mTLS route requirement (#1640). Inside the router, not at the serve boundary, so an MCP
        // `tools/call` replay (cloned from the finished router) is checked and a rejection flows
        // through the response stack. Inner to rate limiting and load shedding, so uncertified
        // clients are throttled; outer to CSRF, so they are refused before a token check.
        tower::util::option_layer(build_client_cert_requirement_layer(config)),
        tower::util::option_layer(build_bot_protection_layer(config)),
        (
            // Outer to CSRF: a request to an x402-priced route with no
            // cookie, or with a `PAYMENT-SIGNATURE` header, cannot be forged
            // cross-site and is gated by x402 itself, so a payment client's
            // `POST` reaches x402 instead of a CSRF `403`.
            tower::util::option_layer(
                config
                    .security
                    .csrf
                    .enabled
                    .then(|| crate::aeo::commerce::X402CsrfLayer::from_config(config, state))
                    .flatten(),
            ),
            tower::util::option_layer(build_csrf_layer(config, signing_keys_opt.clone())),
        ),
        // Inner to CSRF: a replayed `_submit_token` is rejected even with a valid `_csrf` (#1360).
        tower::util::option_layer(submit_token_layer),
        TrustedHostLayer::new(trusted_host_policy),
        tower::util::option_layer(build_ingress_cors_layer(config)),
        (
            tower::util::option_layer(fault_route_layer),
            // x402 payments for `[[aeo.paid_routes]]`: innermost, so rate
            // limits, the trusted-host check, CSRF, the request timeout, and
            // CORS all apply before a facilitator call. Also present on the
            // SSG/ISG path, where the MCP dispatch clone needs it.
            aeo_x402_layer(config, state, None),
        ),
    );

    // User layers (`AppBuilder::layer`, plugins) wrap the group above, as one
    // `ComposedRegisteredLayers` slot. On the SSG/ISG path they are not passed here:
    // `try_build_router_with_static_inner` applies them outside the static-first middleware, so
    // they process pre-rendered responses without a session dependency.
    let custom_layer_count = custom_layers.len();
    if custom_layer_count > 0 {
        tracing::debug!(count = custom_layer_count, "Custom Tower layers applied");
    }

    // ── Middle group: outer to the user layers, inner to the session ────────
    //
    // The timeout is inner to RequestId, so a timeout 503 and its warn log carry the request id.
    // `mirror_cors = true`: it sits outside `CorsLayer`, so its 503 carries CORS headers itself.
    //
    // `request_timeout_ms` does not bound session store I/O (`Session` is outside the timer) or
    // the serve-boundary layers, notably `MethodOverrideLayer`, which buffers a form body before
    // the router runs. Use a store-level deadline (e.g. the Redis command timeout) and a server or
    // proxy read timeout.
    let timeout_layer = build_request_timeout_settings(config, state, route_timeouts, true)
        .map(RequestTimeoutLayer::new);

    // Failure-capsule capture (#1598). Outer to the reporting layer, which seals this request's
    // capture scope into a capsule on failure. Off by default: capsules hold real request data.
    // It is the only place database attribution is armed, so two apps with different capture
    // settings in one process do not disturb each other.
    #[cfg(feature = "reporting")]
    let capture_layer = tower::util::option_layer(config.failure_capture.enabled.then(|| {
        // Same filter composition as the log context below.
        let mut capture_filter_parameters = config.log.filter_parameters.clone();
        capture_filter_parameters.extend(crate::encryption::registered_encrypted_column_names());
        capture_filter_parameters
            .extend(crate::confidential::registered_confidential_column_names());
        let capture_filter = Arc::new(crate::log::filter::ParameterFilter::new(
            &capture_filter_parameters,
            &config.log.unfilter_parameters,
        ));
        // `mut` only on builds that fill in the roles below; a sqlite (or
        // no-`db`) build compiles that block out and records none.
        #[cfg_attr(
            any(not(feature = "db"), feature = "sqlite"),
            allow(
                unused_mut,
                reason = "the role assignment below is compiled out on these builds"
            )
        )]
        let mut capture_settings = crate::capsule::settings_from_config(config);
        // Roles come from the pools actually built, not the configured URLs: a custom
        // `DatabasePoolProvider` may build no pool or ignore a replica, and replay must not
        // rebuild a shape production never ran. PostgreSQL only: that is all replay can rebuild.
        #[cfg(all(feature = "db", not(feature = "sqlite")))]
        {
            capture_settings.db_roles = crate::capsule::observed_db_roles(
                state.pool().is_some(),
                state.replica_pool().is_some(),
            );
        }
        let probe_state = state.clone();
        crate::capsule::CaptureLayer::new(capture_settings, capture_filter)
            .with_state_cache_probe(Arc::new(move || probe_state.has_cache()))
    }));
    #[cfg(not(feature = "reporting"))]
    let capture_layer = tower::layer::util::Identity::new();

    // Request-scoped log context (#1169). Inner to `RequestIdLayer`, which seeds it; outer to
    // tenancy, user layers and the handler, so their `tracing` events share it. The filter
    // mirrors the error-page scrubber.
    let mut log_context_filter_parameters = config.log.filter_parameters.clone();
    log_context_filter_parameters.extend(crate::encryption::registered_encrypted_column_names());
    log_context_filter_parameters
        .extend(crate::confidential::registered_confidential_column_names());
    let log_context_filter = Arc::new(crate::log::filter::ParameterFilter::new(
        &log_context_filter_parameters,
        &config.log.unfilter_parameters,
    ));

    // Error reporting and panic catch. Inner to `RequestIdLayer`, so a panic report has the request
    // id; outer to the timeout, user layers and handler, so their panics become a 500 that still
    // passes through the exception filters. Installed whenever `error-reporting` is on, so the
    // panic catch cannot be configured away.
    #[cfg(feature = "error-reporting")]
    let reporting_layer = crate::reporting::ReportingLayer::new(
        state.error_reporters(),
        config.reporting.enabled,
        config.reporting.sample_rate,
    );
    #[cfg(not(feature = "error-reporting"))]
    let reporting_layer = tower::layer::util::Identity::new();

    // Access log (#999), primary emitter. Inner to RequestId and LogContext, so the event has the
    // request id and span; outer to reporting and the timeout, so it logs the status the client
    // receives. It marks what it logs, so the fallback in `apply_startup_barrier` only logs
    // requests that short-circuit before this layer.
    let access_log_layer = config
        .log
        .access_log
        .then(|| crate::middleware::AccessLogLayer::new(config.log.access_log_exclude.clone()));

    // Server-Timing (#1348). Outer to AccessLog, so its `total` is >= the access log's
    // `duration_ms`. On by default in dev and off in prod, so timings do not leak to anonymous
    // clients.
    let server_timing_layer = crate::config::server_timing_enabled(config)
        .then(|| crate::middleware::ServerTimingLayer::new(true));

    // Cost metering (#1720). Inner to ServerTiming and LogContext, so the tenant that Tenancy
    // resolves is readable when the request completes; outer to everything that does request work.
    let cost_layer = config
        .cost
        .enabled
        .then(|| state.extension::<crate::cost::CostAccountant>())
        .flatten()
        .map(|accountant| {
            crate::middleware::CostLayer::new(
                (*accountant).clone(),
                crate::config::server_timing_enabled(config),
            )
        });

    let tenancy_layer = config.tenancy.enabled.then(|| {
        tracing::debug!("Multi-tenancy middleware enabled");
        axum::middleware::from_fn_with_state(state.clone(), crate::tenancy::tenancy_middleware)
    });

    // `SET LOCAL` timeouts for transactions a handler opens on its own connection, such as a
    // generated repository (#3057); `Db::tx` scopes its own. On even with no global timeout,
    // because a route's `StatementTimeout` reaches this scope through the extractors.
    #[cfg(all(feature = "db", not(feature = "sqlite")))]
    let tx_timeouts_layer = {
        Some(crate::db::TxTimeoutsLayer::new(
            crate::db::TxTimeouts::from_config(&config.database),
        ))
    };
    #[cfg(not(all(feature = "db", not(feature = "sqlite"))))]
    let tx_timeouts_layer: Option<tower::layer::util::Identity> = None;

    // TrustedProxiesLayer is innermost here, just outside the user layers, so
    // `ResolvedClientIdentity` is stamped before any middleware reads ClientAddr, ClientHost or
    // ClientScheme. RequestId shares its resolver, so `X-Request-Id` and `X-Forwarded-*` trust have
    // one source. Listed OUTERMOST FIRST.
    let trusted_proxies_layer = build_trusted_proxies_layer(config);
    let middle_stack = (
        RequestIdLayer::with_entropy(state.entropy_arc())
            .with_inbound_trust(trusted_proxies_layer.resolver()),
        crate::middleware::LogContextLayer::new(log_context_filter),
        tower::util::option_layer(server_timing_layer),
        tower::util::option_layer(cost_layer),
        tower::util::option_layer(access_log_layer),
        capture_layer,
        reporting_layer,
        tower::util::option_layer(timeout_layer),
        tower::util::option_layer(tenancy_layer),
        tower::util::option_layer(tx_timeouts_layer),
        trusted_proxies_layer,
    );

    // Session mode signs the `autumn.ryw` cookie; `signing_keys_opt` is consumed below.
    #[cfg(feature = "db")]
    let signing_keys_for_ryw = signing_keys_opt.clone();

    // Set only when tenancy reads the tenant from the session: a handler that changes that key
    // (an org switch, a tenant-scoped login) needs its deferred idempotency alias keyed by the
    // final tenant, not the one resolved before the handler ran.
    let tenancy_session_key = (config.tenancy.enabled && config.tenancy.source == "session")
        .then(|| Arc::<str>::from(config.tenancy.session_key.as_str()));
    let session_layer = crate::session::build_session_layer(
        &config.session,
        config.profile.as_deref(),
        session_store,
        signing_keys_opt,
        &state.entropy_arc(),
        tenancy_session_key,
    )?
    .with_rotation_hooks(state.session_rotation_hooks());
    tracing::debug!(backend = ?config.session.backend, "Session management enabled");

    // Scopes a task-local `RequestPin` that generated repository reads consult. Outer to Session,
    // so it also covers the session store's reads; the `autumn.ryw` cookie is parsed from the raw
    // `Cookie` header.
    #[cfg(feature = "db")]
    let ryw_layer = tower::util::option_layer(
        (config.database.read_your_writes != crate::config::ReadYourWrites::Off).then(|| {
            let ryw_mode = config.database.read_your_writes;
            let window_secs = config.database.pin_after_write_secs;
            let keys = signing_keys_for_ryw;
            if ryw_mode == crate::config::ReadYourWrites::Session && keys.is_none() {
                tracing::warn!(
                    "read_your_writes = \"session\" requires a configured \
                     security.signing_secret to sign the autumn.ryw cookie; \
                     cross-request pinning is disabled until a secret is set"
                );
            }
            let metrics = state.metrics().clone();
            crate::read_your_writes::ReadYourWritesLayer::new(ryw_mode, window_secs, keys, metrics)
        }),
    );
    #[cfg(not(feature = "db"))]
    let ryw_layer = tower::layer::util::Identity::new();

    // Must match the request inspector's `is_dev_profile`. `profile_is_dev` fails closed on an
    // unset profile, so the dev error overlay is never shown by accident.
    let is_dev = crate::config::profile_is_dev(config.profile.as_deref());

    // Without `maud`, only `ProblemDetailsFilter` is installed; with it, `ErrorPageFilter` also
    // renders HTML error pages for browsers.
    let mut all_filters: Vec<Arc<dyn ExceptionFilter>> =
        vec![Arc::new(ProblemDetailsFilter { is_dev })];
    #[cfg(feature = "maud")]
    {
        // Encrypted (#805) and confidential columns are always scrubbed, even when the app does not
        // list them.
        let mut filter_parameters = config.log.filter_parameters.clone();
        filter_parameters.extend(crate::encryption::registered_encrypted_column_names());
        filter_parameters.extend(crate::confidential::registered_confidential_column_names());
        let renderer = error_page_renderer.unwrap_or_else(error_pages::default_renderer);
        let error_page_filter = crate::middleware::error_page_filter::ErrorPageFilter {
            renderer,
            is_dev,
            parameter_filter: crate::log::filter::ParameterFilter::new(
                &filter_parameters,
                &config.log.unfilter_parameters,
            ),
        };
        all_filters.push(Arc::new(error_page_filter));
    }
    all_filters.extend(exception_filters);

    let count = all_filters.len();
    tracing::debug!(
        count,
        "Registered exception filters (including error page filter)"
    );

    // ── Outermost group: outer to the session ───────────────────────────────
    //
    // Compression is outermost, outside ExceptionFilter, so filters that rebuild the body (e.g.
    // `ProblemDetailsFilter`) run before encoding; otherwise a rebuilt plain body would carry
    // `Content-Encoding: gzip`. User layers (EtagLayer etc.) stay inner, so ETags hash the plain
    // body.
    //
    // ErrorPageContext must sit directly inner to ExceptionFilter, so `WantsHtml` is set before
    // the filter inspects the response. It only attaches to responses that already carry
    // `AutumnErrorInfo`, so no layer between the two may turn a plain response into an error.
    //
    // Full ingress order (outermost → innermost):
    //   [MethodOverride, TrustedProxies, loopback ConnectInfo: wrapped by `App::run` at the
    //   `axum::serve` boundary] ->
    //   TraceContext -> ServerTiming-fallback -> AccessLog-fallback -> StartupBarrier
    //   (`apply_startup_barrier`, called last on the finished router) ->
    //   SecurityHeaders -> [static_gate layers] -> [event-bus context, oauth2 interceptor] ->
    //   Inspector (dev) -> dev live-reload (dev)
    //   (all `build_router_pre_state`, after the MCP dispatch clone) ->
    //   Compression -> ShadowMirror -> AeoNegotiate -> Metrics -> FaultScope ->
    //   ExceptionFilter -> ErrorPageContext -> ReadYourWrites -> Session -> NormalizeBody ->
    //   RequestId -> LogContext -> ServerTiming -> Cost -> AccessLog-primary -> FailureCapture ->
    //   Reporting -> Timeout -> Tenancy -> TxTimeouts -> TrustedProxies ->
    //   [user layers: one slot] ->
    //   UploadConfig -> BodyLimit -> WebhookReplayCleanup -> Criticality -> LoadShed ->
    //   Maintenance -> RateLimitPrincipal -> RateLimit -> MethodOverrideRejection ->
    //   RequireClientCert -> BotProtection -> X402Csrf -> CSRF -> SubmitToken -> TrustedHost ->
    //   CORS -> FaultRoute -> AeoX402 -> [asset cache-control] -> handler
    // Compression through AeoX402 is ONE `Router::layer` call, the merged tuple below.
    // `NormalizeBody` is a body-type adapter, listed to match the tuple. On the SSG/ISG path the
    // user layers and a second compression layer go outside the static-first middleware
    // (`try_build_router_with_static_inner`).
    //
    // Compression carries its own `NormalizeBodyLayer`: `CompressionLayer` changes the body type,
    // and `option_layer`'s `Either` needs both arms to share one `Response` type. This keeps it
    // in the merged call instead of costing its own `Router::layer` level (#2371).
    let compression_layer = tower::util::option_layer(config.compression.enabled.then(|| {
        tracing::info!("Response compression enabled (gzip/brotli)");
        (
            NormalizeBodyLayer,
            tower_http::compression::CompressionLayer::new().compress_when(compression_predicate()),
        )
    }));

    // Listed OUTERMOST FIRST — see the warning at the top of this function.
    let outer_stack = (
        // Shadow mirroring (#1653) is inner to compression, so it tees the handler's plain bytes,
        // which is what the candidate returns too. `None` on the SSG/ISG path (`defer_shadow`).
        tower::util::option_layer(
            (!defer_shadow)
                .then(|| build_shadow_layer(config, state))
                .flatten(),
        ),
        // AEO: Markdown negotiation, `Vary: Accept` and the homepage `Link` header. Inside
        // compression (plain bytes), outside the exception filter (final page). Deferred on the
        // SSG/ISG path, like shadow.
        tower::util::option_layer(
            (!defer_shadow)
                .then(|| aeo_site.as_ref().and_then(|site| site.layer()))
                .flatten(),
        ),
        crate::middleware::MetricsLayer::new(state.metrics.clone()),
        // Outside the exception filters, so the stop condition counts the
        // final status that a filter may set (#3071).
        tower::util::option_layer(fault_scope_layer),
        ExceptionFilterLayer::new(all_filters),
        crate::middleware::error_page_filter::ErrorPageContextLayer { is_dev },
        ryw_layer,
    );

    // ── The single merged application ───────────────────────────────────────
    //
    // One `Router::layer` call for the whole ingress stack, in ingress order (#2193, #2198).
    // `ComposedRegisteredLayers` holds the user-layer slot even when empty; see its docs.
    //
    // Do not put a `SharedService` at the start of this group too: it saves 3 allocations per
    // request but duplicates generic code over the whole group's type, adding 223 MB of debug info
    // to each app binary (#2830).
    let router = router.layer((
        compression_layer,
        outer_stack,
        session_layer,
        NormalizeBodyLayer,
        middle_stack,
        ComposedRegisteredLayers::new(custom_layers),
        inner_stack,
    ));

    // `static_gate` and `SecurityHeadersLayer` are applied by `build_router_pre_state` after the
    // MCP dispatch clone, so a `tools/call` replay never traverses the page-cache gate.
    if let Some(handle) = fault_handle {
        crate::fault_injection::announce(&handle);
        state.insert_extension(handle);
    }
    Ok(router)
}

/// Apply a set of user-registered layer registrations in ONE `Router::layer`
/// call, so that the first-registered layer ends up outermost on ingress —
/// matching [`tower::ServiceBuilder`] ordering. Returns the wrapped router.
///
/// An empty run returns the router untouched: no application, and therefore no
/// `BoxCloneSyncService` nesting level and no boxing adapter.
///
/// Used by the SSG/ISG path, which drains the custom layers and the static
/// gates out of `apply_middleware` and applies them outside the static-first
/// middleware instead. The fully-dynamic path composes both runs into larger
/// merged applications (`apply_middleware` and `build_router_pre_state`).
pub(super) fn apply_layers_in_registration_order(
    router: axum::Router<AppState>,
    layers: Vec<crate::app::CustomLayerRegistration>,
    what: &str,
) -> axum::Router<AppState> {
    let count = layers.len();
    if count == 0 {
        return router;
    }
    tracing::debug!(count, "{what} Tower layers applied");
    router.layer(ComposedRegisteredLayers::new(layers))
}
