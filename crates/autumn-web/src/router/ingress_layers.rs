//! CORS, CSRF, submit-token, bot, proxy, rate-limit and upload layers.

#[cfg(feature = "idempotency")]
use std::time::Duration;

use crate::config::AutumnConfig;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::cors::build_cors_layer;
use super::error::RouterBuildError;
#[cfg(feature = "idempotency")]
use super::idempotency_layers::build_idempotency_store;

/// Kept as a router-level wrapper for this module's unit tests; the main
/// ingress stack composes the layer directly (see `apply_middleware`).
#[cfg(test)]
pub(super) fn apply_cors_middleware<S>(
    router: axum::Router<S>,
    config: &AutumnConfig,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    match build_ingress_cors_layer(config) {
        Some(layer) => router.layer(layer),
        None => router,
    }
}

/// Build the ingress CORS layer, or `None` when no origins are configured.
///
/// Split out of [`apply_cors_middleware`] so the layer can join the composed
/// ingress stack rather than costing its own nesting level (issue #2193).
pub(super) fn build_ingress_cors_layer(
    config: &AutumnConfig,
) -> Option<tower_http::cors::CorsLayer> {
    if config.cors.allowed_origins.is_empty() {
        return None;
    }
    // A browser's paid x402 retry carries `PAYMENT-SIGNATURE`, which its
    // preflight must allow, or the payment never reaches the priced route.
    let pays = config.aeo.enabled
        && config
            .aeo
            .paid_routes
            .iter()
            .any(crate::aeo::commerce::PaidRoute::is_x402)
        // `*` is a wildcard only without credentials (Fetch §3.3.4).
        && !config.cors.allowed_headers.iter().any(|h| {
            (h == "*" && !config.cors.allow_credentials)
                || h.eq_ignore_ascii_case("payment-signature")
        });
    let cors = if pays {
        let mut cors = config.cors.clone();
        cors.allowed_headers.push("payment-signature".to_owned());
        build_cors_layer(&cors)
    } else {
        build_cors_layer(&config.cors)
    };
    tracing::info!(
        origins = ?config.cors.allowed_origins,
        credentials = config.cors.allow_credentials,
        "CORS enabled"
    );
    Some(cors)
}

/// Kept as a router-level wrapper for this module's unit tests; the main
/// ingress stack composes the layer directly (see `apply_middleware`).
#[cfg(test)]
pub(super) fn apply_csrf_middleware<S>(
    router: axum::Router<S>,
    config: &AutumnConfig,
    signing_keys: Option<std::sync::Arc<crate::security::config::ResolvedSigningKeys>>,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    match build_csrf_layer(config, signing_keys) {
        Some(layer) => router.layer(layer),
        None => router,
    }
}

/// Build the CSRF layer, or `None` when CSRF is disabled.
///
/// The mTLS route-requirement layer (#1640), or `None` when no route declares
/// one.
///
/// `None` whenever `[server.tls.client_auth]` is absent, its mode is `off`, or
/// it lists no `required_paths` — the three cases in which the layer would have
/// nothing to enforce. Built here (rather than at the serve boundary) so it
/// sits inside the router; see the call site for why that matters.
#[cfg(feature = "tls")]
pub(super) fn build_client_cert_requirement_layer(
    config: &crate::config::AutumnConfig,
) -> Option<crate::tls::client_auth::RequireClientCertLayer> {
    let client_auth = config.server.tls.as_ref()?.client_auth.as_ref()?;
    if !client_auth.mode.requests_certificate() || client_auth.required_paths.is_empty() {
        return None;
    }
    // Locale-prefixed routing serves `/internal/keys` at `/en/internal/keys`.
    #[cfg(feature = "i18n")]
    let locales = if config.i18n.locale_prefix_enabled {
        crate::router::validated_locale_prefix_locales(&config.i18n)
    } else {
        Vec::new()
    };
    #[cfg(not(feature = "i18n"))]
    let locales = Vec::new();
    Some(
        crate::tls::client_auth::RequireClientCertLayer::for_localized_paths(
            client_auth.required_paths.clone(),
            locales,
        ),
    )
}

/// The `tls`-less build has no client certificates to require, so the slot is
/// always empty. `Identity` only names a type for `option_layer`'s `None` arm.
#[cfg(not(feature = "tls"))]
pub(super) const fn build_client_cert_requirement_layer(
    _config: &crate::config::AutumnConfig,
) -> Option<tower::layer::util::Identity> {
    None
}

/// Split out of [`apply_csrf_middleware`] so the layer can join the composed
/// ingress stack rather than costing its own nesting level (issue #2193).
pub(super) fn build_csrf_layer(
    config: &AutumnConfig,
    signing_keys: Option<std::sync::Arc<crate::security::config::ResolvedSigningKeys>>,
) -> Option<crate::security::CsrfLayer> {
    if config.security.csrf.enabled {
        // The token scan reads a bounded prefix and streams the rest, so the cap is
        // `token_scan_bytes`, not `max_request_size_bytes` (that would buffer whole uploads).
        // Clamped to the global body limit; below it, the whole body fits the scan anyway.
        let effective_scan_bytes = config
            .security
            .csrf
            .token_scan_bytes
            .min(config.security.upload.max_request_size_bytes);
        // A `WebSocket` handshake carries no token; its `Origin` must be this app or an origin
        // the app trusts with credentials.
        let mut csrf_layer = crate::security::CsrfLayer::from_config(&config.security.csrf)
            .with_max_scan_bytes(effective_scan_bytes)
            .with_trusted_origins(config.cors.allowed_origins.iter().cloned());
        if let Some(keys) = signing_keys {
            csrf_layer = csrf_layer.with_signing_keys(keys);
        }
        for endpoint in &config.security.webhooks.endpoints {
            csrf_layer = csrf_layer.with_exempt_path(&endpoint.path);
        }
        // RFC 8058 unsubscribe POSTs come from mailbox providers with no CSRF token. Exempt only
        // the framework-owned endpoint, so a custom override keeps its CSRF.
        #[cfg(feature = "mail")]
        if config.mail.should_mount_unsubscribe_endpoint() {
            csrf_layer = csrf_layer.with_exempt_path(crate::mail::UNSUBSCRIBE_PATH);
        }
        // The inbox verifies its own HMAC signature; a peer service sends no
        // CSRF token.
        #[cfg(feature = "db")]
        if config.outbox.serves_inbox() {
            csrf_layer = csrf_layer.with_exempt_path(crate::outbox::INBOX_PATH);
        }
        tracing::info!("CSRF protection enabled");
        Some(csrf_layer)
    } else {
        None
    }
}

#[cfg(feature = "idempotency")]
/// Apply the one-time submit-token guard (issue #1360).
///
/// Enabled by default. The layer is applied *inner* to the CSRF layer (it is
/// registered before `apply_csrf_middleware`, so on the request path CSRF is
/// validated first): a request bearing a valid `_csrf` but an already-consumed
/// `_submit_token` is still short-circuited by this guard. The store backend
/// mirrors [`build_idempotency_layers`]; the `redis` backend reuses the
/// `[idempotency.redis]` connection settings.
///
/// Kept as a router-level wrapper for this module's unit tests; the main
/// ingress stack composes the layer directly (see `apply_middleware`).
#[cfg(test)]
pub(super) fn apply_submit_token_middleware<S>(
    router: axum::Router<S>,
    config: &AutumnConfig,
    is_production: bool,
) -> Result<axum::Router<S>, RouterBuildError>
where
    S: Clone + Send + Sync + 'static,
{
    Ok(
        match build_submit_token_layer(config, &AppState::for_test(), is_production)? {
            Some(layer) => router.layer(layer),
            None => router,
        },
    )
}

/// Build the one-time submit-token layer, or `None` when it is disabled.
///
/// Split out of [`apply_submit_token_middleware`] so the layer can join the
/// composed ingress stack rather than costing its own nesting level
/// (issue #2193). The production memory-backend guard still surfaces as an
/// `Err`, before any layer is applied.
#[cfg(feature = "idempotency")]
pub(super) fn build_submit_token_layer(
    config: &AutumnConfig,
    state: &AppState,
    is_production: bool,
) -> Result<Option<SubmitLayer>, RouterBuildError> {
    let cfg = &config.security.submit_token;
    if !cfg.enabled {
        return Ok(None);
    }

    // Submit tokens are on by default, so production can resolve to the per-process memory
    // store, which cannot dedupe across replicas. As for idempotency, an explicit `"memory"`
    // fails fast and an inherited default only warns, so an upgrade never requires Redis to boot.
    match cfg.production_memory_guard(config.idempotency.backend, is_production) {
        crate::security::config::SubmitTokenMemoryGuard::Ok => {}
        crate::security::config::SubmitTokenMemoryGuard::WarnInherited => {
            tracing::warn!(
                "[security.submit_token].backend resolved to the in-memory store in production \
                 (inherited from [idempotency].backend, which is unset or memory). \
                 Single-replica deployments are fine, but multi-replica deployments need a shared \
                 backend: configure [idempotency] with backend = \"redis\" (or set \
                 [security.submit_token].backend = \"redis\") so consumed tokens are shared across \
                 replicas — otherwise a duplicate submit can slip through on a different replica."
            );
        }
        crate::security::config::SubmitTokenMemoryGuard::FailExplicit => {
            return Err(RouterBuildError::InvalidSubmitTokenBackend(
                "the in-memory submit-token backend is not safe for multi-replica production use. \
                 Set `[security.submit_token].backend = \"redis\"` in autumn.toml (it reuses the \
                 [idempotency.redis] connection settings), or remove the explicit `backend` \
                 override to inherit `[idempotency].backend`."
                    .to_owned(),
            ));
        }
    }

    let ttl = Duration::from_secs(cfg.ttl_secs);
    // An explicit `[security.submit_token].backend` wins; otherwise inherit
    // `[idempotency].backend` (#1360). `resolved_backend` keeps this in step with
    // `build_idempotency_layers`.
    let backend = cfg.resolved_backend(config.idempotency.backend);
    let store = build_idempotency_store(backend, config, state, ttl, "submit_token")?;

    let mut layer = crate::security::SubmitTokenLayer::new(store, cfg)
        .with_max_scan_bytes(config.security.upload.max_request_size_bytes);
    for endpoint in &config.security.webhooks.endpoints {
        layer = layer.with_exempt_path(&endpoint.path);
    }
    #[cfg(feature = "mail")]
    if config.mail.should_mount_unsubscribe_endpoint() {
        layer = layer.with_exempt_path(crate::mail::UNSUBSCRIBE_PATH);
    }
    #[cfg(feature = "db")]
    if config.outbox.serves_inbox() {
        layer = layer.with_exempt_path(crate::outbox::INBOX_PATH);
    }
    tracing::info!(
        backend = ?backend,
        inherited = cfg.backend.is_none(),
        ttl_secs = cfg.ttl_secs,
        "One-time submit-token protection enabled"
    );
    Ok(Some(layer))
}

/// Build the CAPTCHA/bot-protection layer, or `None` when it is disabled.
///
/// Called only by [`apply_middleware`], which places it in the composed ingress
/// stack rather than spending its own `Router::layer` call — and therefore its
/// own nesting level — on it (issue #2193). The former
/// `apply_bot_protection_middleware` router wrapper was removed with its last
/// caller.
pub(super) fn build_bot_protection_layer(
    config: &AutumnConfig,
) -> Option<crate::security::captcha::BotProtectionLayer> {
    if config.bot_protection.enabled {
        // `captcha_exempt_paths`, not `csrf.exempt_paths`: a CSRF exemption must not also bypass
        // bot protection.
        let mut exempt = config.security.captcha_exempt_paths.clone();
        for endpoint in &config.security.webhooks.endpoints {
            exempt.push(endpoint.path.clone());
        }
        // One-click unsubscribe POSTs carry no CAPTCHA token; exempt the
        // framework-owned endpoint when mounted.
        #[cfg(feature = "mail")]
        if config.mail.should_mount_unsubscribe_endpoint() {
            exempt.push(crate::mail::UNSUBSCRIBE_PATH.to_owned());
        }
        #[cfg(feature = "db")]
        if config.outbox.serves_inbox() {
            exempt.push(crate::outbox::INBOX_PATH.to_owned());
        }
        let layer =
            crate::security::captcha::BotProtectionLayer::from_config(&config.bot_protection)
                .with_max_scan_bytes(config.security.upload.max_request_size_bytes)
                .with_exempt_paths(exempt);
        tracing::info!(
            provider = ?config.bot_protection.provider,
            dev_bypass = config.bot_protection.dev_bypass,
            "Bot protection (CAPTCHA) enabled"
        );
        Some(layer)
    } else {
        None
    }
}

pub(super) async fn populate_rate_limit_principal(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // Verified session identity only. No `Authorization` fallback: this layer runs outside
    // route-scoped auth (`RequireApiToken`), so a bearer token here is unverified, and keying on it
    // would let a caller mint unlimited buckets or exhaust another user's. Without a principal the
    // limiter keys on IP. For per-token limits, put a `RateLimitLayer` inside `RequireApiToken`.
    if let Some(session) = req.extensions().get::<crate::session::Session>() {
        let auth_session_key = state.auth_session_key();
        // The operator's id while impersonating, so their throttle events and
        // budget stay their own.
        if let Some(user_id) =
            crate::auth::impersonation::throttle_principal_id(session, auth_session_key).await
        {
            req.extensions_mut()
                .insert(crate::security::RateLimitPrincipal(user_id));
        }
    }
    next.run(req).await
}

/// Kept as a router-level wrapper for the `/mcp` envelope; the main ingress
/// stack composes the layer directly (see `apply_middleware`).
#[cfg(feature = "mcp")]
pub(super) fn apply_trusted_proxies_middleware<S>(
    router: axum::Router<S>,
    config: &AutumnConfig,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router.layer(build_trusted_proxies_layer(config))
}

/// Build the trusted-proxy resolution layer.
///
/// **Unconditional** — the `if` below gates only the log line; the layer itself
/// is always installed, because `ResolvedClientIdentity` must be stamped for
/// every request whether or not any proxy ranges are configured. Split out of
/// [`apply_trusted_proxies_middleware`] so the layer can join the composed
/// ingress stack rather than costing its own nesting level (issue #2193).
pub(super) fn build_trusted_proxies_layer(
    config: &AutumnConfig,
) -> crate::security::TrustedProxiesLayer {
    let tp = &config.security.trusted_proxies;
    if tp.trust_forwarded_headers || !tp.ranges.is_empty() || tp.trusted_hops.is_some() {
        tracing::info!(
            ranges = ?tp.ranges,
            trusted_hops = ?tp.trusted_hops,
            "Centralized trusted-proxy resolution enabled"
        );
    }
    crate::security::TrustedProxiesLayer::from_config(tp)
}

/// Kept as a router-level wrapper for the `/mcp` envelope and this module's
/// unit tests; the main ingress stack composes the layer directly (see
/// `apply_middleware`).
#[cfg(any(test, feature = "mcp"))]
pub(super) fn apply_rate_limit_middleware(
    mut router: axum::Router<AppState>,
    config: &AutumnConfig,
    state: &AppState,
) -> axum::Router<AppState> {
    let (limiter, principal_keying) = build_rate_limit_layers(config, state);
    if let Some(limiter) = limiter {
        router = router.layer(limiter);
    }
    // Applied second, so it is OUTER to the limiter on ingress: the principal
    // must be populated before `extract_key` runs.
    if principal_keying {
        router = router.layer(axum::middleware::from_fn_with_state(
            state.clone(),
            populate_rate_limit_principal,
        ));
    }
    router
}

/// Build the rate-limit layer, plus a flag for whether the
/// authenticated-principal keying shim is needed.
///
/// Returns `(None, false)` when rate limiting is disabled. Split out of
/// [`apply_rate_limit_middleware`] so both layers can join the composed ingress
/// stack rather than costing two more nesting levels (issue #2193). The shim is
/// returned as a flag rather than a layer because it is an
/// `axum::middleware::from_fn_with_state` closure whose type cannot be named
/// across a function boundary; the caller constructs it in place.
pub(super) fn build_rate_limit_layers(
    config: &AutumnConfig,
    state: &AppState,
) -> (Option<crate::security::RateLimitLayer>, bool) {
    if config.security.rate_limit.enabled {
        let tp = &config.security.trusted_proxies;
        let rl = &config.security.rate_limit;
        let has_top_level_proxy_config =
            tp.trust_forwarded_headers || !tp.ranges.is_empty() || tp.trusted_hops.is_some();
        // An explicit `security.rate_limit` proxy config wins: the top-level resolver is
        // injected only when that section has none.
        let has_rate_limit_proxy_config =
            rl.trust_forwarded_headers || !rl.trusted_proxies.is_empty();
        // Shares its bucket with the `/mcp` envelope limiter, so it honors
        // `RateLimitEnvelopeCounted` to avoid charging a `tools/call` twice. User-installed
        // limiters do not, so MCP replays still consume their per-route buckets.
        let mut layer = crate::security::RateLimitLayer::from_config(rl)
            .honoring_mcp_exempt()
            .with_clock(state.clock.clone());
        if has_top_level_proxy_config && !has_rate_limit_proxy_config {
            let resolver = crate::security::ProxyResolver::from_config(tp);
            layer = layer.with_proxy_resolver(resolver);
        }
        tracing::info!(
            rps = config.security.rate_limit.requests_per_second,
            burst = config.security.rate_limit.burst,
            "Rate limiting enabled"
        );
        let principal_keying = config.security.rate_limit.key_strategy
            == crate::security::KeyStrategy::AuthenticatedPrincipal;
        (Some(layer), principal_keying)
    } else {
        (None, false)
    }
}

/// Kept as a router-level wrapper for this module's unit tests; the main
/// ingress stack composes the layer directly (see `apply_middleware`).
#[cfg(test)]
pub(super) fn apply_upload_middleware<S>(
    router: axum::Router<S>,
    config: &AutumnConfig,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let (body_limit, upload_config) = build_upload_layers(config);
    // Copies the order of `apply_middleware`'s `inner_stack` (extension outer to the body
    // limit); keep the two in sync. Inner-first here: the last `Router::layer` call is outermost.
    router
        .layer(body_limit)
        .layer(axum::Extension(upload_config))
}

/// Resolve the two always-applied upload guards: the global body-size cap and
/// the [`UploadConfig`](crate::security::config::UploadConfig) the `Multipart`
/// extractor reads per-file limits from.
///
/// Split out of [`apply_upload_middleware`] so [`apply_middleware`] can place
/// both in the composed ingress stack (issue #2193).
pub(super) fn build_upload_layers(
    config: &AutumnConfig,
) -> (
    axum::extract::DefaultBodyLimit,
    crate::security::config::UploadConfig,
) {
    let upload_config = config.security.upload.clone();
    let max_request_size = upload_config.max_request_size_bytes;
    tracing::info!(
        max_request_size_bytes = max_request_size,
        max_file_size_bytes = upload_config.max_file_size_bytes,
        allowed_mime_types = ?upload_config.allowed_mime_types,
        "Request body size limits enabled (applies to all content types)"
    );
    // The global cap covers every body type; `Multipart` refines it per file. Callers install the
    // config with `axum::Extension`, which avoids `from_fn`'s per-request boxing (#2193).
    (
        axum::extract::DefaultBodyLimit::max(max_request_size),
        upload_config,
    )
}

/// The layer type `build_submit_token_layer` returns.
#[cfg(feature = "idempotency")]
pub(super) type SubmitLayer = crate::security::SubmitTokenLayer;
/// With `idempotency` off there is no submit-token layer.
#[cfg(not(feature = "idempotency"))]
pub(super) type SubmitLayer = tower::layer::util::Identity;

#[cfg(not(feature = "idempotency"))]
#[allow(clippy::unnecessary_wraps)]
pub(super) fn build_submit_token_layer(
    config: &AutumnConfig,
    _state: &AppState,
    is_production: bool,
) -> Result<Option<SubmitLayer>, RouterBuildError> {
    if is_production && config.security.submit_token.enabled {
        tracing::warn!(
            "[security.submit_token] is enabled, but this build lacks the `idempotency` \
             feature. Duplicate submits are not blocked"
        );
    }
    Ok(None)
}
