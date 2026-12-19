use axum::{
    extract::State,
    http::Request,
    middleware::Next,
    response::{IntoResponse, Response},
};
use http_body::Body as HttpBody;
use pin_project_lite::pin_project;
#[cfg(feature = "jwt")]
use secrecy::ExposeSecret;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

mod id;

pub use id::TenantId;

tokio::task_local! {
    pub static CURRENT_TENANT: Option<TenantId>;
}

/// Extractor for the request's tenant.
///
/// Reads the tenant the tenancy middleware scoped, or resolves it from the
/// request with the configured `tenancy.source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tenant(pub TenantId);

impl axum::extract::FromRequestParts<crate::AppState> for Tenant {
    type Rejection = crate::AutumnError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &crate::AppState,
    ) -> Result<Self, Self::Rejection> {
        // If the tenancy middleware already scoped the tenant, read it instead of extracting again.
        if let Some(tenant_id) = TenantId::current() {
            return Ok(Self(tenant_id));
        }

        let config = state
            .extension::<crate::config::AutumnConfig>()
            .ok_or_else(|| {
                crate::AutumnError::service_unavailable_msg("Config is not available")
            })?;
        #[cfg(feature = "custom-domains")]
        let domains =
            state.extension::<std::sync::Arc<crate::custom_domain::CustomDomainRegistry>>();
        let proxies = header_proxy_trust(state, &config);
        let tenant_id = extract_tenant_impl(
            parts,
            &config,
            #[cfg(feature = "custom-domains")]
            domains.as_deref().map(AsRef::as_ref),
            proxies.as_deref(),
        )
        .await?;
        Ok(Self(TenantId::from(tenant_id)))
    }
}

/// The tenant of the current task, or `""` when none is in scope.
///
/// Framework-owned per-principal tables (notifications, push) store this in a
/// `tenant_id` column. `""` is the "no tenant" value, so an app without
/// tenancy keeps a plain `NOT NULL DEFAULT ''` column.
pub(crate) fn current_tenant_id() -> String {
    TenantId::current()
        .map(TenantId::into_string)
        .unwrap_or_default()
}

/// Run `future` with `tenant_id` as the current tenant.
///
/// Use it outside the tenancy middleware, for example in a job or a test.
/// Takes a [`TenantId`], a `String` or a `&str`.
pub async fn with_tenant<F, R>(tenant_id: impl Into<TenantId>, future: F) -> R
where
    F: Future<Output = R>,
{
    CURRENT_TENANT.scope(Some(tenant_id.into()), future).await
}

/// Resolve the request's tenant, recording it into a failure capsule and
/// serving it from one during replay (#1634).
///
/// Wrapping the resolver — rather than the middleware — puts the seam on the
/// one path both the [`Tenant`] extractor and [`tenancy_middleware`] take, so
/// a capsule cannot miss the tenant because the app resolves it in a handler
/// instead of a layer.
///
/// Replay serves the *recorded* tenant without re-running resolution: the
/// resolution reads live tenant configuration (a header allow-list, a session
/// lookup, a subdomain map) that the machine doing the replaying generally
/// does not have, and a replay that re-derived a different tenant would judge
/// the handler on data the failing request never saw.
#[allow(clippy::missing_errors_doc, clippy::too_many_lines)]
pub async fn extract_tenant_from_parts(
    parts: &mut axum::http::request::Parts,
    config: &crate::config::AutumnConfig,
) -> Result<TenantId, crate::AutumnError> {
    extract_tenant_impl(
        parts,
        config,
        #[cfg(feature = "custom-domains")]
        None,
        None,
    )
    .await
    .map(TenantId::from)
}

/// The proxies that can set the tenant header: the peer addresses in
/// `security.trusted_proxies.ranges`. `trusted_hops` does not count, because a
/// client that connects directly can forge the `X-Forwarded-For` chain.
pub(crate) struct HeaderProxyTrust(Vec<crate::security::trusted_proxies::CidrRange>);

impl HeaderProxyTrust {
    fn from_config(proxies: &crate::security::TrustedProxiesConfig) -> Self {
        if !proxies.trust_forwarded_headers {
            return Self(Vec::new());
        }
        Self(
            proxies
                .ranges
                .iter()
                .filter_map(|range| crate::security::trusted_proxies::CidrRange::parse(range))
                .collect(),
        )
    }

    /// True when the peer address is in a trusted range.
    fn allows(&self, parts: &axum::http::request::Parts) -> bool {
        parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .is_some_and(|axum::extract::ConnectInfo(peer)| {
                self.0.iter().any(|range| range.contains(peer.ip()))
            })
    }
}

/// The policy, built once per app, when the header source uses
/// `header_trust = "trusted_proxy"`.
pub(crate) fn header_proxy_trust(
    state: &crate::AppState,
    config: &crate::config::AutumnConfig,
) -> Option<std::sync::Arc<HeaderProxyTrust>> {
    (config.tenancy.source == "header"
        && config.tenancy.header_trust == Some(crate::config::TenantHeaderTrust::TrustedProxy))
    .then(|| {
        state.extension_or_insert_with(|| {
            HeaderProxyTrust::from_config(&config.security.trusted_proxies)
        })
    })
}

/// [`extract_tenant_from_parts`] with the trusted-proxy policy cached in `state`.
pub(crate) async fn extract_tenant_with_state(
    parts: &mut axum::http::request::Parts,
    config: &crate::config::AutumnConfig,
    state: &crate::AppState,
) -> Result<String, crate::AutumnError> {
    let proxies = header_proxy_trust(state, config);
    extract_tenant_impl(
        parts,
        config,
        #[cfg(feature = "custom-domains")]
        None,
        proxies.as_deref(),
    )
    .await
}

/// [`extract_tenant_from_parts`], plus the custom-domain registry (#1635).
///
/// A hostname a tenant connected is not a subdomain of `tenancy.base_domain`,
/// so subdomain resolution would reject it. Consulting the registry FIRST — and
/// only for a domain that has reached `Active` — is what routes
/// `app.clientco.com` to its owning tenant while an unregistered outside host
/// keeps its 400.
///
/// Applies only to `tenancy.source = "subdomain"`, where the `Host` header is
/// already what identifies the tenant. Under a credential-backed source
/// (`header`, `session`, `jwt`) the registry is not consulted at all.
///
/// Callers holding an `AppState` pass
/// [`CustomDomainRegistry::from_state`](crate::custom_domain::CustomDomainRegistry::from_state);
/// `None` is the pre-#1635 behaviour.
///
/// # Errors
///
/// Returns the same rejection as [`extract_tenant_from_parts`] when the
/// configured source cannot resolve a tenant.
#[cfg(feature = "custom-domains")]
pub async fn extract_tenant_from_parts_with_domains(
    parts: &mut axum::http::request::Parts,
    config: &crate::config::AutumnConfig,
    domains: Option<&crate::custom_domain::CustomDomainRegistry>,
) -> Result<TenantId, crate::AutumnError> {
    extract_tenant_impl(parts, config, domains, None)
        .await
        .map(TenantId::from)
}

/// `proxies` is the cached policy for `header_trust = "trusted_proxy"`.
/// `None` makes the header check build it from `config`.
async fn extract_tenant_impl(
    parts: &mut axum::http::request::Parts,
    config: &crate::config::AutumnConfig,
    #[cfg(feature = "custom-domains")] domains: Option<&crate::custom_domain::CustomDomainRegistry>,
    proxies: Option<&HeaderProxyTrust>,
) -> Result<String, crate::AutumnError> {
    let replayed = replayed_tenant();
    match &replayed {
        ReplayedTenant::NoTape | ReplayedTenant::RecordedFailure | ReplayedTenant::Unchecked => {}
        ReplayedTenant::Resolved(tenant_id) => return Ok(tenant_id.clone()),
        // The capsule has no tenant lookup. Live resolution would succeed on
        // input the recording never had, so fail closed (#2351 item 13).
        ReplayedTenant::Unrecorded => {
            return Err(crate::AutumnError::internal_server_error(
                std::io::Error::other(
                    "the replayed run resolved a tenant, which the capsule has no recording for; \
                     live tenant resolution was not consulted",
                ),
            ));
        }
    }
    // Only under `source = "subdomain"`, where `Host` is already the tenant signal. Other sources
    // take the tenant from a credential the client cannot forge; letting `Host` outrank it would
    // let any authenticated user reach another tenant by setting one header.
    #[cfg(feature = "custom-domains")]
    if config.tenancy.enabled
        && config.tenancy.source == "subdomain"
        && let Some(registry) = domains
        && let Some(host) = request_host(parts)
        && let Some(tenant_id) = registry.tenant_for_host(&host)
    {
        if matches!(replayed, ReplayedTenant::RecordedFailure) {
            return Err(tenant_resolved_after_recorded_failure());
        }
        let bound = check_session_tenant(parts, config, tenant_id).await;
        record_tenant(bound.as_ref().ok().map(String::as_str));
        return bound;
    }
    // A recorded failed lookup runs the real resolver again. The recorded
    // request's headers are restored verbatim, so a run whose recorded failure
    // *was* a tenant-resolution error reproduces that error. A capsule does not
    // keep the session cookie, so a recorded session-binding failure can resolve
    // here. The check below then fails the replay closed.
    let resolved = match extract_tenant_from_parts_inner(parts, config, proxies).await {
        Ok(tenant_id) => check_session_tenant(parts, config, tenant_id).await,
        Err(error) => Err(error),
    };
    // The recording failed here. A lookup that now succeeds would run the
    // request under a tenant production never had, so fail closed.
    if matches!(replayed, ReplayedTenant::RecordedFailure) && resolved.is_ok() {
        return Err(tenant_resolved_after_recorded_failure());
    }
    // A failure is recorded too, so replay can tell it from a lookup the
    // recording never made.
    record_tenant(resolved.as_ref().ok().map(String::as_str));
    resolved
}

/// Check `tenant_id` against the tenant the session holds.
///
/// A session that holds `tenancy.session_key` binds the request to that
/// tenant. Without this check, a user of tenant A can select tenant B with a
/// header, a host name or a token. A session without the key does not bind.
async fn check_session_tenant(
    parts: &axum::http::request::Parts,
    config: &crate::config::AutumnConfig,
    tenant_id: String,
) -> Result<String, crate::AutumnError> {
    // The session source read the tenant from this key.
    if config.tenancy.source == "session" {
        return Ok(tenant_id);
    }
    let Some(session) = parts.extensions.get::<crate::session::Session>() else {
        return Ok(tenant_id);
    };
    // An empty value does not bind. The values must be equal, with the same case.
    let mismatch = session
        .value_matches(&config.tenancy.session_key, |bound| {
            !bound.trim().is_empty() && bound != tenant_id
        })
        .await;
    if mismatch {
        return Err(crate::AutumnError::forbidden_msg(
            "the tenant does not match the session",
        ));
    }
    Ok(tenant_id)
}

// The `capsule` module is behind the `reporting` feature, so both halves of the
// seam have a no-op twin for builds without it.

/// Log a lookup that resolved where the recording failed, and return the
/// error that fails the run closed.
fn tenant_resolved_after_recorded_failure() -> crate::AutumnError {
    note_tenant_resolved_after_recorded_failure();
    crate::AutumnError::internal_server_error(std::io::Error::other(
        "the recorded tenant lookup failed, but the replayed run resolved a tenant",
    ))
}

/// What a capsule replay says about the tenant lookup.
enum ReplayedTenant {
    /// No replay serves this task.
    NoTape,
    /// The recording resolved this tenant.
    Resolved(String),
    /// The recording tried and failed.
    RecordedFailure,
    /// The recording has no tenant lookup. The tape logged a divergence.
    Unrecorded,
    /// A v3 capsule with no tenant lookup. Resolve, and do not check.
    Unchecked,
}

/// The tenant a capsule replay serves, when one is serving this task.
#[cfg(feature = "reporting")]
fn replayed_tenant() -> ReplayedTenant {
    use crate::capsule::effects::TenantVerdict;
    let Some(tape) = crate::capsule::effects::current_tape() else {
        return ReplayedTenant::NoTape;
    };
    match tape.tenant() {
        TenantVerdict::Resolved(id) => ReplayedTenant::Resolved(id),
        TenantVerdict::RecordedFailure => ReplayedTenant::RecordedFailure,
        TenantVerdict::Unrecorded => ReplayedTenant::Unrecorded,
        TenantVerdict::Unchecked => ReplayedTenant::Unchecked,
    }
}

/// Log a tenant that resolved where the recording failed.
#[cfg(feature = "reporting")]
fn note_tenant_resolved_after_recorded_failure() {
    if let Some(tape) = crate::capsule::effects::current_tape() {
        tape.tenant_resolved_after_recorded_failure();
    }
}

/// No capsule support compiled in: never a replay.
#[cfg(not(feature = "reporting"))]
const fn note_tenant_resolved_after_recorded_failure() {}

/// No capsule support compiled in: never a replay.
#[cfg(not(feature = "reporting"))]
const fn replayed_tenant() -> ReplayedTenant {
    ReplayedTenant::NoTape
}

/// Tee the lookup's result into the in-flight request's capsule. `None` is a
/// failed lookup.
#[cfg(feature = "reporting")]
fn record_tenant(tenant_id: Option<&str>) {
    if let Some(scope) = crate::capsule::current_scope() {
        scope.record_tenant(crate::capsule::TenantEffect {
            id: tenant_id.map(ToOwned::to_owned),
        });
    }
}

/// No capsule support compiled in: nothing to record.
#[cfg(not(feature = "reporting"))]
const fn record_tenant(_tenant_id: Option<&str>) {}

/// The request's effective host, preferring the proxy-resolved one.
///
/// The `X-Forwarded-Host` a trusted upstream set (resolved into
/// [`crate::security::ResolvedClientIdentity`]) wins over the raw `Host`
/// header, so a deployment behind a load balancer sees the name the client
/// actually asked for. `None` when neither is present or the header is not
/// UTF-8.
fn request_host(parts: &axum::http::request::Parts) -> Option<String> {
    parts
        .extensions
        .get::<crate::security::ResolvedClientIdentity>()
        .and_then(|id| id.host.clone())
        .or_else(|| {
            parts
                .headers
                .get(axum::http::header::HOST)
                .and_then(|h| h.to_str().ok())
                .map(ToOwned::to_owned)
        })
}

/// Check that `tenancy.header_trust` lets this sender set the tenant header.
fn check_header_sender(
    parts: &axum::http::request::Parts,
    config: &crate::config::AutumnConfig,
    proxies: Option<&HeaderProxyTrust>,
) -> Result<(), crate::AutumnError> {
    match config.tenancy.header_trust {
        // `run` refuses this config at start. This arm covers a router built without `run`.
        None => Err(crate::AutumnError::internal_server_error_msg(
            crate::config::TENANT_HEADER_TRUST_MISSING,
        )),
        Some(crate::config::TenantHeaderTrust::AnyClient) => Ok(()),
        Some(crate::config::TenantHeaderTrust::TrustedProxy) => {
            let trusted = proxies.map_or_else(
                || HeaderProxyTrust::from_config(&config.security.trusted_proxies).allows(parts),
                |trust| trust.allows(parts),
            );
            if trusted {
                Ok(())
            } else {
                Err(crate::AutumnError::forbidden_msg(
                    "the tenant header is accepted only from a trusted proxy",
                ))
            }
        }
    }
}

#[allow(
    clippy::too_many_lines,
    clippy::needless_pass_by_ref_mut,
    reason = "the `&mut Parts` signature mirrors the public wrapper and axum's \
              `FromRequestParts` contract; narrowing it here would force the \
              caller to reborrow"
)]
async fn extract_tenant_from_parts_inner(
    parts: &mut axum::http::request::Parts,
    config: &crate::config::AutumnConfig,
    proxies: Option<&HeaderProxyTrust>,
) -> Result<String, crate::AutumnError> {
    if !config.tenancy.enabled {
        return Err(crate::AutumnError::service_unavailable_msg(
            "Tenancy is not enabled; set [tenancy] enabled = true in autumn.toml",
        ));
    }

    match config.tenancy.source.as_str() {
        "header" => {
            check_header_sender(parts, config, proxies)?;
            let mut values = parts.headers.get_all(&config.tenancy.header_name).iter();
            let header_value = values.next().ok_or_else(|| {
                crate::AutumnError::bad_request_msg(format!(
                    "Missing required tenant header: {}",
                    config.tenancy.header_name
                ))
            })?;
            // A proxy that adds its value, and does not replace the client's,
            // sends two. Do not guess which one is the proxy's.
            if values.next().is_some() {
                return Err(crate::AutumnError::bad_request_msg(format!(
                    "More than one tenant header: {}",
                    config.tenancy.header_name
                )));
            }
            let val = header_value
                .to_str()
                .map_err(|_| {
                    crate::AutumnError::bad_request_msg(format!(
                        "Invalid UTF-8 in tenant header: {}",
                        config.tenancy.header_name
                    ))
                })?
                .to_string();
            if val.trim().is_empty() {
                return Err(crate::AutumnError::bad_request_msg(format!(
                    "Tenant header {} is empty",
                    config.tenancy.header_name
                )));
            }
            Ok(val)
        }
        "subdomain" => {
            let host_owned = match request_host(parts) {
                Some(host) => host,
                // A present-but-undecodable `Host` is a different operator
                // problem from an absent one, so it keeps its own message.
                None if parts.headers.contains_key(axum::http::header::HOST) => {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Invalid UTF-8 in Host header",
                    ));
                }
                None => {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Missing Host header for subdomain tenancy",
                    ));
                }
            };

            let host = host_owned.as_str();
            let host_only = host.split(':').next().unwrap_or(host).trim();

            if host_only.parse::<std::net::IpAddr>().is_ok() {
                return Err(crate::AutumnError::bad_request_msg(
                    "IP address host not allowed in subdomain mode",
                ));
            }

            // DNS hostnames are case-insensitive.
            let host_lower = host_only.to_lowercase();

            if let Some(ref base_domain) = config.tenancy.base_domain {
                let base_domain_clean = base_domain.trim().to_lowercase();
                if !host_lower.ends_with(base_domain_clean.as_str()) {
                    return Err(crate::AutumnError::bad_request_msg(format!(
                        "Host does not match base domain: {base_domain_clean}"
                    )));
                }
                if host_lower.len() <= base_domain_clean.len() {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Apex domain not allowed in subdomain mode",
                    ));
                }
                let prefix_len = host_lower.len() - base_domain_clean.len();
                if !host_lower[..prefix_len].ends_with('.') {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Invalid subdomain format",
                    ));
                }
                let subdomain_part = &host_lower[..prefix_len - 1];
                let tenant = subdomain_part.split('.').next().ok_or_else(|| {
                    crate::AutumnError::bad_request_msg("Unable to extract subdomain tenant")
                })?;
                if tenant.trim().is_empty() {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Extracted subdomain tenant is empty",
                    ));
                }
                Ok(tenant.to_string())
            } else {
                let labels: Vec<&str> = host_lower.split('.').filter(|s| !s.is_empty()).collect();
                if labels.is_empty() {
                    return Err(crate::AutumnError::bad_request_msg("Empty host header"));
                }

                if labels.len() < 2 {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Apex or local host without subdomain not allowed",
                    ));
                }

                if labels.len() == 2 && labels[1] != "localhost" {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Apex domain not allowed in subdomain mode",
                    ));
                }

                let tenant = labels[0].to_string();
                if tenant.trim().is_empty() {
                    return Err(crate::AutumnError::bad_request_msg(
                        "Extracted subdomain tenant is empty",
                    ));
                }
                Ok(tenant)
            }
        }
        "session" => {
            let session = parts
                .extensions
                .get::<crate::session::Session>()
                .ok_or_else(|| {
                    crate::AutumnError::internal_server_error_msg(
                        "SessionLayer not installed but session tenancy source is configured",
                    )
                })?;
            let tenant = session
                .get(&config.tenancy.session_key)
                .await
                .ok_or_else(|| {
                    crate::AutumnError::unauthorized_msg(format!(
                        "Tenant ID missing from session key: {}",
                        config.tenancy.session_key
                    ))
                })?;
            if tenant.trim().is_empty() {
                return Err(crate::AutumnError::unauthorized_msg(format!(
                    "Tenant ID in session key {} is empty",
                    config.tenancy.session_key
                )));
            }
            Ok(tenant)
        }
        // Fail closed: without `jsonwebtoken` the token cannot be verified,
        // and an unverified claim must never pick the tenant. `run` refuses
        // this config at boot; this arm covers a router built without `run`.
        #[cfg(not(feature = "jwt"))]
        "jwt" => Err(crate::AutumnError::internal_server_error_msg(
            crate::config::JWT_FEATURE_MISSING,
        )),
        #[cfg(feature = "jwt")]
        "jwt" => {
            let auth_header = parts
                .headers
                .get(axum::http::header::AUTHORIZATION)
                .ok_or_else(|| {
                    crate::AutumnError::unauthorized_msg(
                        "Missing Authorization header for JWT tenancy",
                    )
                })?;
            let auth_str = auth_header.to_str().map_err(|_| {
                crate::AutumnError::unauthorized_msg("Invalid UTF-8 in Authorization header")
            })?;

            if auth_str.len() < 7
                || !auth_str.is_char_boundary(7)
                || !auth_str[..7].eq_ignore_ascii_case("bearer ")
            {
                return Err(crate::AutumnError::unauthorized_msg(
                    "Invalid Authorization header format. Expected Bearer <token>",
                ));
            }
            let token = &auth_str[7..];

            let secret = config.tenancy.jwt_secret.as_ref().ok_or_else(|| {
                crate::AutumnError::unauthorized_msg("JWT secret is not configured")
            })?;

            let mut validation = ::jsonwebtoken::Validation::default();
            if let Some(ref iss) = config.tenancy.jwt_issuer {
                validation.set_issuer(::std::slice::from_ref(iss));
            }
            if let Some(ref aud) = config.tenancy.jwt_audience {
                validation.set_audience(&[aud.as_str()]);
            } else {
                validation.validate_aud = false;
            }

            // An empty secret is refused here, so it fails closed.
            let decoding_key =
                ::jsonwebtoken::DecodingKey::from_secret(secret.expose_secret().as_bytes())
                    .map_err(|e| {
                        crate::AutumnError::unauthorized_msg(format!("JWT secret is unusable: {e}"))
                    })?;
            let token_data =
                ::jsonwebtoken::decode::<serde_json::Value>(token, &decoding_key, &validation)
                    .map_err(|e| {
                        crate::AutumnError::unauthorized_msg(format!("JWT validation failed: {e}"))
                    })?;

            // `set_audience` checks `aud` only when the claim is present and accepts tokens that
            // omit it, so reject a missing `aud` here.
            if let Some(ref expected_aud) = config.tenancy.jwt_audience {
                let aud_ok = token_data.claims.get("aud").is_some_and(|v| match v {
                    serde_json::Value::String(s) => s == expected_aud,
                    serde_json::Value::Array(arr) => arr
                        .iter()
                        .any(|e| e.as_str() == Some(expected_aud.as_str())),
                    _ => false,
                });
                if !aud_ok {
                    return Err(crate::AutumnError::unauthorized_msg(
                        "JWT audience validation failed: missing or invalid aud claim",
                    ));
                }
            }

            let tenant = token_data
                .claims
                .get(&config.tenancy.jwt_claim)
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    crate::AutumnError::unauthorized_msg(format!(
                        "Tenant claim '{}' missing from JWT payload",
                        config.tenancy.jwt_claim
                    ))
                })?
                .to_string();

            if tenant.trim().is_empty() {
                return Err(crate::AutumnError::unauthorized_msg(format!(
                    "Tenant claim '{}' in JWT payload is empty",
                    config.tenancy.jwt_claim
                )));
            }
            Ok(tenant)
        }
        other => Err(crate::AutumnError::internal_server_error_msg(format!(
            "Unsupported tenancy source: {other}"
        ))),
    }
}

/// Returns true when `path` is exempt from tenant resolution.
///
/// A path is public if:
/// - it matches any entry in `tenancy.public_paths` (slash-boundary prefix; empty
///   entries and trailing slashes in the list are normalized away so they can't
///   accidentally exempt everything),
/// - it matches the configured health/liveness/readiness/startup probe paths,
/// - it is under the actuator prefix (e.g. `/actuator/prometheus`) — so Prometheus
///   scraping and ops tooling are never blocked by tenancy, or
/// - it exactly equals `tenancy.login_redirect` — so the redirect target itself is
///   always reachable even if the operator forgot to add it to `public_paths`,
///   preventing an infinite redirect loop.
///
/// The `OpenAPI`/docs endpoint is deliberately **not** auto-exempted: its mounted
/// path comes from the programmatic `OpenApiConfig::openapi_json_path` (set via
/// `AppBuilder::openapi(...)`), which is not visible from `AutumnConfig` here and
/// can differ from the `[openapi]` `path` field. An app that wants its spec public
/// under tenancy should list that path in `tenancy.public_paths`.
///
/// Matching uses the same slash-boundary prefix semantics as the rest of the
/// framework (CSRF, CAPTCHA): `/login` matches `/login` and `/login/sso` but not
/// `/login-admin`.
fn is_public_path(path: &str, config: &crate::config::AutumnConfig) -> bool {
    // With locale-prefix routing (#1251), `/login` is served at `/en/login`, but every exemption
    // below is configured unprefixed. Without the strip, an exempt page under a locale prefix
    // would fail tenant resolution and redirect-loop through `login_redirect`.
    let path = strip_locale_prefix_for_tenancy(path, config);

    // `path_matches_route_prefix(path, "")` is true for every path, so an empty entry (a stray
    // `public_paths` item, `health.path = ""`) would exempt the whole app.
    let matches =
        |prefix: &str| !prefix.is_empty() && crate::router::path_matches_route_prefix(path, prefix);

    // `/static/` matches like `/static`, but a bare `"/"` is kept rather than trimmed to "".
    let user_paths_match = config.tenancy.public_paths.iter().any(|p| {
        let p = if p.len() > 1 {
            p.trim_end_matches('/')
        } else {
            p.as_str()
        };
        matches(p)
    });

    // A relative `login_redirect` target is exempt, or a missing `public_paths` entry would loop
    // the redirect. An absolute target is not: `server.host` is the bind address, so same-origin
    // cannot be told from an external IdP here; list it in `public_paths`. Parsing as a URI
    // matches `/login?next=/dashboard` by path.
    let redirect_match = config
        .tenancy
        .login_redirect
        .as_deref()
        .and_then(|target| target.parse::<axum::http::Uri>().ok())
        .filter(|uri| uri.authority().is_none())
        .is_some_and(|uri| uri.path() == path);

    // Normalize the prefix as the actuator router does before mounting, so `ops/` or `/ops/`
    // still match the endpoints mounted at `/ops/...`.
    let actuator_prefix = crate::actuator::normalize_actuator_prefix(&config.actuator.prefix);
    let actuator_match = if actuator_prefix.is_empty() {
        // A root mount: exempt each endpoint path, not the whole root.
        crate::actuator::actuator_endpoint_paths(
            &actuator_prefix,
            crate::actuator::ActuatorExposure::of(&config.actuator),
        )
        .iter()
        .any(|p| matches(p))
    } else {
        matches(&actuator_prefix)
    };

    // Probes mount at their exact path, not a subtree, so a prefix match would wrongly exempt an
    // app's own `/health/history`.
    let probe_match = path == config.health.path
        || path == config.health.live_path
        || path == config.health.ready_path
        || path == config.health.startup_path;

    // The CSRF token route serves a page with no session yet, such as a public edge login
    // page, and holds no tenant data. It is mounted only while CSRF is on.
    let csrf_match = config.security.csrf.enabled && path == crate::security::csrf_route::CSRF_PATH;

    user_paths_match || redirect_match || probe_match || actuator_match || csrf_match
}

/// Strips a leading `/{locale}` segment from `path` when locale-prefix
/// routing (issue #1251) is enabled and that segment names a configured
/// supported locale, so [`is_public_path`] evaluates the same logical path
/// regardless of which locale prefix carried the request. Returns `path`
/// unchanged otherwise (feature off, routing disabled, no matching locale
/// segment, or `path` itself matches a configured locale-prefix exclusion).
///
/// That last case matters: a route excluded from locale-prefix routing
/// (`[i18n] locale_prefix_exclude`/an auto-excluded `#[static_get]` route)
/// was never actually nested under `/{locale}` — its first segment merely
/// *resembles* a locale. E.g. locale `en`, exclusion `/en`, public path
/// `/login`: `/en/login` is a real, still-tenant-scoped route (excluded from
/// locale-prefixing), not the locale-prefixed `/login` — stripping it would
/// wrongly exempt it from tenant resolution (Codex review).
///
/// **Known limitation** (Codex review): this heuristic can't see the actual
/// route table — only `AutumnConfig` — so a raw/opaque route registered via
/// `AppBuilder::scoped()`/`merge()`/`nest()` at a literal path that happens
/// to start with a supported locale segment (e.g. a scoped `/en/login`, not
/// tracked in either exclusion list because it was never part of the
/// locale-prefix-eligible `routes![...]` table to begin with) is
/// indistinguishable here from a genuinely locale-prefixed `/login`. Closing
/// this gap for real would require tenancy to run *after* axum has already
/// resolved routing (so it could see the nest-specific `UriPrefixedLocale`
/// extension) rather than as an outer layer ahead of dispatch — a larger
/// layering change out of scope for issue #1251. An app with this exact
/// combination (tenancy + locale-prefix routing + an opaque route whose
/// literal path shadows a locale segment) should rename the route or list
/// it in `tenancy.public_paths`/handle tenancy explicitly for that path.
#[cfg(feature = "i18n")]
fn strip_locale_prefix_for_tenancy<'a>(
    path: &'a str,
    config: &crate::config::AutumnConfig,
) -> &'a str {
    if !config.i18n.locale_prefix_enabled {
        return path;
    }
    if config
        .i18n
        .locale_prefix_exclude_exact
        .iter()
        .any(|p| p == path)
        || crate::router::matches_locale_exclude_prefix(path, &config.i18n.locale_prefix_exclude)
    {
        return path;
    }
    let Some(rest) = path.strip_prefix('/') else {
        return path;
    };
    let (segment, remainder) = rest
        .find('/')
        .map_or((rest, ""), |idx| (&rest[..idx], &rest[idx..]));
    if config.i18n.supported_locales.iter().any(|l| l == segment) {
        if remainder.is_empty() { "/" } else { remainder }
    } else {
        path
    }
}

#[cfg(not(feature = "i18n"))]
const fn strip_locale_prefix_for_tenancy<'a>(
    path: &'a str,
    _config: &crate::config::AutumnConfig,
) -> &'a str {
    path
}

pub async fn tenancy_middleware(
    State(state): State<crate::AppState>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let Some(config) = state.extension::<crate::config::AutumnConfig>() else {
        return crate::AutumnError::internal_server_error_msg("AutumnConfig not found in AppState")
            .into_response();
    };

    if !config.tenancy.enabled {
        return next.run(request).await;
    }

    let (mut parts, body) = request.into_parts();

    // Public paths need no tenant, or a session/jwt-sourced app could never show a login page.
    if is_public_path(parts.uri.path(), &config) {
        return next.run(Request::from_parts(parts, body)).await;
    }

    #[cfg(feature = "custom-domains")]
    let domains = crate::custom_domain::CustomDomainRegistry::from_state(&state);
    let proxies = header_proxy_trust(&state, &config);
    let tenant_id = match extract_tenant_impl(
        &mut parts,
        &config,
        #[cfg(feature = "custom-domains")]
        domains.as_deref(),
        proxies.as_deref(),
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            // Redirect a 401 to the login page only for clients that accept HTML; API clients
            // expect the 401. Other errors pass through so real bugs are not masked as redirects.
            if e.status() == axum::http::StatusCode::UNAUTHORIZED
                && let Some(target) = &config.tenancy.login_redirect
                && parts
                    .headers
                    .get(axum::http::header::ACCEPT)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|accept| accept.contains("text/html"))
            {
                return axum::response::Redirect::to(target).into_response();
            }
            return e.into_response();
        }
    };

    let tenant_id = TenantId::from(tenant_id);
    // Every later log event in this request carries the tenant id (#1169).
    crate::log::context::set_tenant_id(tenant_id.as_str());

    // Per-tenant bulkheads (#3072). The request permit lives until the
    // response head is ready, as an admission permit does.
    let bulkheads =
        state.extension_or_insert_with(|| TenantBulkheads::from_config(&config.tenancy));
    let acquired = bulkheads
        .requests
        .as_ref()
        .map(|bulkhead| bulkhead.try_acquire(&tenant_id));
    if matches!(acquired, Some(None)) {
        state.metrics.record_tenant_request_rejection();
        let origin = parts.headers.get(axum::http::header::ORIGIN);
        return tenant_bulkhead_rejection(tenant_id.as_str(), &config.cors, origin);
    }
    let _request_permit = acquired.flatten();

    let request = Request::from_parts(parts, body);
    let tenant_id_clone = tenant_id.clone();

    // Building a handle does not create a cell; `current_tenant_cell()` does, on first use.
    // Routes that never touch tenant memory leave the registry untouched, even with
    // request-controlled ids.
    let registry = state.extension_or_insert_with(|| {
        crate::tenant_cell::TenantCellRegistry::with_limits(
            config.tenancy.max_cells,
            (config.tenancy.idle_ttl_secs > 0)
                .then(|| std::time::Duration::from_secs(config.tenancy.idle_ttl_secs)),
        )
    });
    // The id is an `Arc<str>`, so cloning the handle here and on every body frame copies no id.
    let handle = crate::tenant_cell::TenantCellHandle::from_shared(
        (*registry).clone(),
        std::sync::Arc::from(tenant_id.as_str()),
        config.tenancy.quota_bytes,
    );
    let handle_for_body = Some(handle.clone());

    let run = crate::tenant_cell::CURRENT_TENANT_CELL.scope(Some(handle), next.run(request));
    let response = match bulkheads.db.clone() {
        Some(db) => {
            CURRENT_TENANT
                .scope(
                    Some(tenant_id),
                    crate::bulkhead::TENANT_DB_BULKHEAD.scope(db, run),
                )
                .await
        }
        None => CURRENT_TENANT.scope(Some(tenant_id), run).await,
    };

    let (parts, body) = response.into_parts();
    let wrapped = TenantPropagatingBody {
        inner: body,
        tenant_id: tenant_id_clone,
        handle: handle_for_body,
        db_bulkhead: bulkheads.db.clone(),
    };
    Response::from_parts(parts, axum::body::Body::new(wrapped))
}

/// The per-tenant bulkheads of an app (#3072), made once from
/// `[tenancy]` and kept in the app state.
struct TenantBulkheads {
    /// `tenancy.max_concurrent_requests`.
    requests: Option<std::sync::Arc<crate::bulkhead::TenantBulkhead>>,
    /// `tenancy.max_db_connections`.
    db: Option<std::sync::Arc<crate::bulkhead::TenantBulkhead>>,
}

impl TenantBulkheads {
    fn from_config(config: &crate::config::TenancyConfig) -> Self {
        let make = |max: usize| (max > 0).then(|| crate::bulkhead::TenantBulkhead::new(max));
        Self {
            requests: make(config.max_concurrent_requests),
            db: make(config.max_db_connections),
        }
    }
}

/// The `503` for a request over its tenant's cap. Same shape as an
/// admission shed: Problem Details, `Retry-After: 1` and the CORS headers.
/// The tenancy layer runs outside `CorsLayer`, so it adds them itself.
fn tenant_bulkhead_rejection(
    tenant_id: &str,
    cors: &crate::config::CorsConfig,
    origin: Option<&axum::http::HeaderValue>,
) -> Response {
    tracing::debug!(tenant = %tenant_id, "tenant request cap reached");
    let mut response = crate::AutumnError::service_unavailable_msg(
        "Too many concurrent requests for this tenant; try again shortly.",
    )
    .into_response();
    response.headers_mut().insert(
        axum::http::header::RETRY_AFTER,
        axum::http::HeaderValue::from_static("1"),
    );
    if !cors.allowed_origins.is_empty() {
        crate::router::mirror_cors_headers(cors, origin, &mut response);
    }
    response
}

pin_project! {
    /// A response body wrapper that re-establishes the tenant context
    /// for each poll of the inner body, so lazy/streaming bodies can
    /// access tenant-scoped repositories during their polling phase.
    pub struct TenantPropagatingBody<B> {
        #[pin]
        pub inner: B,
        pub tenant_id: TenantId,
        pub handle: Option<crate::tenant_cell::TenantCellHandle>,
        // The `tenancy.max_db_connections` bulkhead (#3072): a checkout while the body is polled
        // counts against it.
        pub db_bulkhead: Option<std::sync::Arc<crate::bulkhead::TenantBulkhead>>,
    }
}

impl<B> HttpBody for TenantPropagatingBody<B>
where
    B: HttpBody,
{
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.project();
        let tenant_id = this.tenant_id.clone();
        let handle = this.handle.clone();
        let inner = this.inner;
        CURRENT_TENANT.sync_scope(Some(tenant_id), || {
            crate::tenant_cell::CURRENT_TENANT_CELL.sync_scope(handle, || match this.db_bulkhead {
                Some(db) => crate::bulkhead::TENANT_DB_BULKHEAD
                    .sync_scope(std::sync::Arc::clone(db), || inner.poll_frame(cx)),
                None => inner.poll_frame(cx),
            })
        })
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// A trait implemented by model insertable helper types to dynamically set tenant ID.
///
/// This sets or appends the tenant ID before database insertion. This avoids SQL duplicate
/// column errors when a model already has a manual (non-default) `tenant_id` field.
#[cfg(feature = "db")]
pub trait TenantInsertable<'a, Table> {
    type Values;
    fn tenant_values(self, tenant_id: &'a str) -> Self::Values;
}

/// Metadata about a model's `tenant_id` struct field.
#[cfg(feature = "db")]
pub trait ModelTenantIdMeta {
    /// True if the struct has a manual `tenant_id` field.
    const HAS_MANUAL_TENANT_ID: bool;
    /// Sets the tenant ID field on the struct if it has one.
    fn try_set_tenant_id(&mut self, tenant_id: &str);
}

/// A trait that bridges a Diesel table to its `tenant_id` column.
#[cfg(feature = "db")]
pub trait HasTenantIdColumn {
    type Column: ::diesel::Expression;
    fn column() -> Self::Column;
}

/// A selector helper to choose between different insertable values.
#[cfg(feature = "db")]
pub struct TenantInsertableValuesSelector<'a, T, Table, const HAS_MANUAL: bool> {
    pub inner: T,
    pub tenant_id: &'a str,
    pub _marker: std::marker::PhantomData<Table>,
}

/// A trait implemented by selector variants to get the actual insertable values.
#[cfg(feature = "db")]
pub trait GetInsertableValues {
    type Values;
    fn get_values(self) -> Self::Values;
}

#[cfg(feature = "db")]
impl<T, Table> GetInsertableValues for TenantInsertableValuesSelector<'_, T, Table, true>
where
    T: ModelTenantIdMeta,
{
    type Values = T;
    fn get_values(mut self) -> Self::Values {
        self.inner.try_set_tenant_id(self.tenant_id);
        self.inner
    }
}

#[cfg(feature = "db")]
impl<'a, T, Table> GetInsertableValues for TenantInsertableValuesSelector<'a, T, Table, false>
where
    Table: HasTenantIdColumn,
    Table::Column: ::diesel::ExpressionMethods,
    <Table::Column as ::diesel::Expression>::SqlType: ::diesel::sql_types::SqlType,
    &'a str: ::diesel::expression::AsExpression<<Table::Column as ::diesel::Expression>::SqlType>,
{
    type Values = (T, ::diesel::dsl::Eq<Table::Column, &'a str>);
    fn get_values(self) -> Self::Values {
        use ::diesel::ExpressionMethods;
        (self.inner, Table::column().eq(self.tenant_id))
    }
}

/// The tenant id of a record field, as a string slice.
///
/// `""` is the "no tenant" value: a `None` field reads as `""`, the same
/// value framework tables store. Generated code uses it to build the
/// broadcast topic with [`scoped_topic`].
pub trait DisplayTenantId {
    /// The tenant id, or `""` when there is none.
    fn tenant_id_str(&self) -> &str;
}

impl DisplayTenantId for String {
    fn tenant_id_str(&self) -> &str {
        self
    }
}

impl DisplayTenantId for Option<String> {
    fn tenant_id_str(&self) -> &str {
        self.as_deref().unwrap_or_default()
    }
}

impl DisplayTenantId for TenantId {
    fn tenant_id_str(&self) -> &str {
        self.as_str()
    }
}

impl DisplayTenantId for Option<TenantId> {
    fn tenant_id_str(&self) -> &str {
        self.as_ref().map_or("", TenantId::as_str)
    }
}

/// The broadcast topic of `topic` for `tenant`.
///
/// A tenant gives `tenant:{id}:{topic}`. No tenant (`None` or `""`) gives
/// `topic` itself, so no tenant id can name the no-tenant topic. A
/// `tenant_scoped` repository publishes on this topic. A subscriber builds
/// the same one:
///
/// ```
/// use autumn_web::tenancy::{scoped_topic, TenantId};
///
/// assert_eq!(scoped_topic(&TenantId::new("acme"), "posts"), "tenant:acme:posts");
/// assert_eq!(scoped_topic(&None::<TenantId>, "posts"), "posts");
/// ```
#[must_use]
pub fn scoped_topic<T>(tenant: &T, topic: impl fmt::Display) -> String
where
    T: DisplayTenantId + ?Sized,
{
    let id = tenant.tenant_id_str();
    if id.is_empty() {
        topic.to_string()
    } else {
        format!("tenant:{id}:{topic}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::ResolvedClientIdentity;

    /// A body that takes a database permit each time it is polled (#3072).
    struct PermitProbeBody {
        outcome: std::sync::Arc<std::sync::Mutex<Option<bool>>>,
    }

    impl HttpBody for PermitProbeBody {
        type Data = bytes::Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
            let rejected = crate::bulkhead::acquire_db_permit().is_err();
            *self.outcome.lock().unwrap() = Some(rejected);
            Poll::Ready(None)
        }
    }

    #[cfg(feature = "jwt")]
    fn jwt_tenancy_config(secret: &str) -> crate::config::AutumnConfig {
        let mut config = crate::config::AutumnConfig::default();
        config.tenancy.enabled = true;
        config.tenancy.source = "jwt".to_string();
        config.tenancy.jwt_claim = "company".to_string();
        config.tenancy.jwt_secret = Some(secret.to_string().into());
        config
    }

    #[cfg(feature = "jwt")]
    fn bearer_parts(token: &str) -> axum::http::request::Parts {
        axum::http::Request::builder()
            .header("Authorization", format!("Bearer {token}"))
            .body(())
            .expect("request")
            .into_parts()
            .0
    }

    #[cfg(feature = "jwt")]
    fn hs256_token(secret: &[u8]) -> String {
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &serde_json::json!({ "company": "acme", "exp": 10_000_000_000_u64 }),
            &jsonwebtoken::EncodingKey::from_secret(secret).expect("non-empty HMAC key"),
        )
        .expect("encode")
    }

    /// A configured secret verifies a token and yields the tenant claim.
    #[cfg(feature = "jwt")]
    #[tokio::test]
    async fn a_jwt_signed_with_the_secret_yields_its_tenant() {
        let config = jwt_tenancy_config("s3cret");
        let mut parts = bearer_parts(&hs256_token(b"s3cret"));
        let tenant = extract_tenant_from_parts(&mut parts, &config)
            .await
            .expect("valid token");
        assert_eq!(tenant, "acme");
    }

    /// An empty secret fails closed: jsonwebtoken refuses the key, so no
    /// token is accepted.
    #[cfg(feature = "jwt")]
    #[tokio::test]
    async fn an_empty_jwt_secret_rejects_every_token() {
        let config = jwt_tenancy_config("");
        let mut parts = bearer_parts(&hs256_token(b"s3cret"));
        let err = extract_tenant_from_parts(&mut parts, &config)
            .await
            .expect_err("empty secret");
        assert!(err.to_string().contains("JWT secret is unusable"), "{err}");
    }

    /// A streaming body is in the database bulkhead too (#3072).
    #[test]
    fn a_streaming_body_poll_is_inside_the_db_bulkhead() {
        let bulkhead = crate::bulkhead::TenantBulkhead::new(1);
        let _held = bulkhead.try_acquire("acme").expect("the one permit");
        let outcome = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mut wrapped = TenantPropagatingBody {
            inner: PermitProbeBody {
                outcome: std::sync::Arc::clone(&outcome),
            },
            tenant_id: TenantId::new("acme"),
            handle: None,
            db_bulkhead: Some(bulkhead),
        };
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        let _ = Pin::new(&mut wrapped).poll_frame(&mut cx);
        assert_eq!(
            *outcome.lock().unwrap(),
            Some(true),
            "the body's checkout counts against the tenant's cap"
        );
    }

    /// The cell registry and the handle take a `TenantId` or a string, and
    /// both name the same cell.
    #[test]
    fn tenant_cell_registry_takes_a_typed_tenant_id() {
        let reg = crate::tenant_cell::TenantCellRegistry::new();
        let acme = TenantId::new("acme");
        let typed = reg.get_or_create(&acme, 1_000);
        let plain = reg.get("acme").expect("resident");
        assert!(std::sync::Arc::ptr_eq(&typed, &plain));
        let handle = crate::tenant_cell::TenantCellHandle::new(reg.clone(), &acme, 1_000);
        assert!(std::sync::Arc::ptr_eq(&handle.cell(), &typed));
        assert!(reg.evict(&acme).is_some());
        assert!(reg.get(&acme).is_none());
    }

    /// The middleware clones the tenant-cell handle for the body, and the body
    /// clones it on every frame: the clones share one tenant id.
    #[test]
    fn tenant_cell_handle_clones_share_one_tenant_id() {
        let reg = crate::tenant_cell::TenantCellRegistry::new();
        let handle =
            crate::tenant_cell::TenantCellHandle::new(reg.clone(), "acme".to_owned(), 1_000);
        let clone = handle.clone();
        assert_eq!(clone.tenant_id(), "acme");
        assert!(
            std::ptr::eq(handle.tenant_id(), clone.tenant_id()),
            "clones share the id"
        );
        let debug = format!("{clone:?}");
        assert!(debug.contains("tenant_id: \"acme\""), "{debug}");

        // The middleware's constructor keeps the caller's allocation.
        let shared: std::sync::Arc<str> = std::sync::Arc::from("globex");
        let from_shared = crate::tenant_cell::TenantCellHandle::from_shared(
            reg,
            std::sync::Arc::clone(&shared),
            1_000,
        );
        assert!(std::ptr::eq(
            from_shared.tenant_id().as_ptr(),
            shared.as_ptr()
        ));
        assert_eq!(from_shared.cell().tenant_id(), "globex");
    }

    /// A handler runs inside the tenant's database bulkhead (#3072).
    #[tokio::test]
    async fn a_handler_is_inside_the_db_bulkhead() {
        use tower::ServiceExt as _;
        let state = crate::AppState::for_test();
        let mut config = crate::config::AutumnConfig::default();
        config.tenancy.enabled = true;
        config.tenancy.source = "header".to_string();
        config.tenancy.header_trust = Some(crate::config::TenantHeaderTrust::AnyClient);
        config.tenancy.header_name = "x-tenant-id".to_string();
        config.tenancy.max_db_connections = 1;
        state.insert_extension(config);
        let app = axum::Router::new()
            .route(
                "/",
                axum::routing::get(|| async {
                    let first = crate::bulkhead::acquire_db_permit();
                    let second = crate::bulkhead::acquire_db_permit();
                    let held = matches!(first, Ok(Some(_)));
                    if held && second.is_err() {
                        axum::http::StatusCode::OK
                    } else {
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR
                    }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                tenancy_middleware,
            ))
            .with_state(state);
        let request = axum::http::Request::builder()
            .uri("/")
            .header("x-tenant-id", "acme")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::OK,
            "one permit, then a 503 for the same tenant"
        );
    }

    fn subdomain_config() -> crate::config::AutumnConfig {
        let mut c = crate::config::AutumnConfig::default();
        c.tenancy.enabled = true;
        c.tenancy.source = "subdomain".to_string();
        c
    }

    fn subdomain_config_with_base(base: &str) -> crate::config::AutumnConfig {
        let mut c = subdomain_config();
        c.tenancy.base_domain = Some(base.to_string());
        c
    }

    fn make_parts(host: &str) -> axum::http::request::Parts {
        let (parts, ()) = axum::http::Request::builder()
            .uri("http://ignored/")
            .header(axum::http::header::HOST, host)
            .body(())
            .unwrap()
            .into_parts();
        parts
    }

    fn make_parts_with_identity(
        host_header: &str,
        resolved_host: &str,
    ) -> axum::http::request::Parts {
        let (mut parts, ()) = axum::http::Request::builder()
            .uri("http://ignored/")
            .header(axum::http::header::HOST, host_header)
            .body(())
            .unwrap()
            .into_parts();
        parts.extensions.insert(ResolvedClientIdentity {
            addr: None,
            host: Some(resolved_host.to_string()),
            scheme: None,
        });
        parts
    }

    /// When no `ResolvedClientIdentity` extension is present, subdomain mode falls
    /// back to the raw Host header as before.
    #[tokio::test]
    async fn subdomain_falls_back_to_host_header_without_extension() {
        let config = subdomain_config();
        let mut parts = make_parts("tenant1.example.com");
        let result = extract_tenant_from_parts(&mut parts, &config).await;
        assert_eq!(result.unwrap(), "tenant1");
    }

    #[cfg(feature = "custom-domains")]
    #[tokio::test]
    async fn the_domain_aware_entry_point_matches_the_plain_one_without_a_registry() {
        let config = subdomain_config();
        let mut parts = make_parts("tenant1.example.com");
        let result = extract_tenant_from_parts_with_domains(&mut parts, &config, None).await;
        assert_eq!(result.unwrap(), "tenant1");
    }

    /// #2351 item 13: an active replay tape with no tenant entry fails closed.
    /// Live resolution would succeed here, and the run would depend on input
    /// the recording never had.
    #[cfg(feature = "reporting")]
    #[tokio::test]
    async fn a_replay_with_no_recorded_tenant_fails_closed() {
        let config = subdomain_config();
        let mut parts = make_parts("tenant1.example.com");
        let tape = std::sync::Arc::new(crate::capsule::ReplayEffects::new(
            crate::capsule::CapsuleEffects::default(),
        ));
        let result = crate::capsule::with_effect_tape(
            std::sync::Arc::clone(&tape),
            extract_tenant_from_parts(&mut parts, &config),
        )
        .await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(tape.divergences().len(), 1);
    }

    /// Review fix: a lookup the recording saw fail must not succeed on replay.
    #[cfg(feature = "reporting")]
    #[tokio::test]
    async fn a_recorded_failure_that_now_resolves_fails_closed() {
        let config = subdomain_config();
        let mut parts = make_parts("tenant1.example.com");
        let tape = std::sync::Arc::new(crate::capsule::ReplayEffects::new(
            crate::capsule::CapsuleEffects {
                tenant: Some(crate::capsule::TenantEffect { id: None }),
                ..crate::capsule::CapsuleEffects::default()
            },
        ));
        let result = crate::capsule::with_effect_tape(
            std::sync::Arc::clone(&tape),
            extract_tenant_from_parts(&mut parts, &config),
        )
        .await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(tape.divergences().len(), 1);
    }

    /// #2351 item 13: capture records a failed lookup, so replay can tell it
    /// from a lookup the recording never made.
    #[cfg(feature = "reporting")]
    #[tokio::test]
    async fn a_failed_tenant_lookup_is_recorded() {
        let config = subdomain_config();
        let mut parts = make_parts("example.com");
        let scope = std::sync::Arc::new(crate::capsule::CaptureScope::new(
            "tenant-test".to_owned(),
            std::sync::Arc::new(crate::capsule::CaptureSettings::default()),
            std::sync::Arc::new(crate::log::filter::ParameterFilter::default()),
        ));
        let result = crate::capsule::capture::with_capture_scope(
            std::sync::Arc::clone(&scope),
            extract_tenant_from_parts(&mut parts, &config),
        )
        .await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(
            scope.effects_snapshot().tenant,
            Some(crate::capsule::TenantEffect { id: None })
        );
    }

    /// When `ResolvedClientIdentity.host` is present, subdomain mode uses it instead
    /// of the raw Host header so that X-Forwarded-Host from trusted proxies is honoured.
    #[tokio::test]
    async fn subdomain_uses_resolved_host_from_extension() {
        let config = subdomain_config();
        // Raw Host header is the internal address; resolved host is the public subdomain.
        let mut parts = make_parts_with_identity("internal.cluster.local", "tenant1.example.com");
        let result = extract_tenant_from_parts(&mut parts, &config).await;
        assert_eq!(result.unwrap(), "tenant1");
    }

    /// With a configured `base_domain`, the resolved host is matched against it.
    #[tokio::test]
    async fn subdomain_uses_resolved_host_with_base_domain() {
        let config = subdomain_config_with_base("example.com");
        let mut parts = make_parts_with_identity("internal.cluster.local", "acme.example.com");
        let result = extract_tenant_from_parts(&mut parts, &config).await;
        assert_eq!(result.unwrap(), "acme");
    }

    /// Port suffixes in the resolved host are stripped before subdomain extraction.
    #[tokio::test]
    async fn subdomain_strips_port_from_resolved_host() {
        let config = subdomain_config_with_base("example.com");
        let mut parts =
            make_parts_with_identity("internal.cluster.local", "tenant2.example.com:8080");
        let result = extract_tenant_from_parts(&mut parts, &config).await;
        assert_eq!(result.unwrap(), "tenant2");
    }

    /// When `ResolvedClientIdentity.host` is `None` (layer ran but found no host),
    /// subdomain mode falls back to the raw Host header.
    #[tokio::test]
    async fn subdomain_falls_back_when_resolved_host_is_none() {
        let config = subdomain_config();
        let (mut parts, ()) = axum::http::Request::builder()
            .uri("http://ignored/")
            .header(axum::http::header::HOST, "tenant3.example.com")
            .body(())
            .unwrap()
            .into_parts();
        parts.extensions.insert(ResolvedClientIdentity {
            addr: None,
            host: None,
            scheme: None,
        });
        let result = extract_tenant_from_parts(&mut parts, &config).await;
        assert_eq!(result.unwrap(), "tenant3");
    }

    fn public_paths_config(paths: &[&str]) -> crate::config::AutumnConfig {
        let mut c = crate::config::AutumnConfig::default();
        c.tenancy.public_paths = paths.iter().map(|s| (*s).to_string()).collect();
        c
    }

    /// A configured public path matches itself and any slash-delimited subpath.
    #[test]
    fn public_path_exact_and_subtree_match() {
        let c = public_paths_config(&["/login", "/static"]);
        assert!(is_public_path("/login", &c));
        assert!(is_public_path("/login/sso", &c));
        assert!(is_public_path("/static/css/app.css", &c));
    }

    /// Exemptions do not bleed into adjacent prefixes or unrelated routes.
    #[test]
    fn public_path_does_not_bleed_to_adjacent_prefix() {
        let c = public_paths_config(&["/login"]);
        assert!(!is_public_path("/login-admin", &c));
        assert!(!is_public_path("/dashboard", &c));
    }

    /// Codex review (P1): once locale-prefix routing (issue #1251) is on, a
    /// public route like `/login` is actually reachable at `/en/login` — the
    /// exemption must follow the locale prefix, or the locale-prefixed
    /// request is never exempt and its failed tenant resolution redirects
    /// back into a bare `login_redirect` that immediately locale-redirects
    /// right back into the same failure (an infinite loop).
    #[cfg(feature = "i18n")]
    #[test]
    fn public_path_exemption_follows_the_locale_prefix() {
        let mut c = public_paths_config(&["/login"]);
        c.i18n.locale_prefix_enabled = true;
        c.i18n.supported_locales = vec!["en".to_owned(), "es".to_owned()];

        assert!(is_public_path("/login", &c), "bare path must stay exempt");
        assert!(is_public_path("/en/login", &c));
        assert!(is_public_path("/es/login/sso", &c));
        assert!(
            !is_public_path("/en/dashboard", &c),
            "the locale prefix must not exempt an otherwise non-public route"
        );
        assert!(
            !is_public_path("/fr/login", &c),
            "an unsupported locale segment must not be stripped"
        );
    }

    /// Codex review (P1): a path that itself matches a configured
    /// locale-prefix exclusion was never actually nested under `/{locale}` —
    /// its first segment merely resembles a locale — so it must NOT be
    /// stripped. Locale `en`, exclusion `/en`, public path `/login`: `/en/login`
    /// is a real, still-tenant-scoped route (excluded from locale-prefixing),
    /// not the locale-prefixed `/login`.
    #[cfg(feature = "i18n")]
    #[test]
    fn locale_lookalike_prefix_is_not_stripped_when_it_matches_an_exclusion() {
        let mut c = public_paths_config(&["/login"]);
        c.i18n.locale_prefix_enabled = true;
        c.i18n.supported_locales = vec!["en".to_owned()];
        c.i18n.locale_prefix_exclude = vec!["/en".to_owned()];

        assert!(
            !is_public_path("/en/login", &c),
            "/en/login matches the /en exclusion, so it must stay tenant-scoped, \
             not be treated as the locale-prefixed /login"
        );
    }

    /// The `login_redirect` auto-exemption (preventing an infinite redirect
    /// loop) must also follow the locale prefix.
    #[cfg(feature = "i18n")]
    #[test]
    fn login_redirect_exemption_follows_the_locale_prefix() {
        let mut c = crate::config::AutumnConfig::default();
        c.tenancy.login_redirect = Some("/login".to_owned());
        c.i18n.locale_prefix_enabled = true;
        c.i18n.supported_locales = vec!["en".to_owned()];

        assert!(is_public_path("/en/login", &c));
    }

    /// Locale-prefix routing off (the default) must not strip anything —
    /// `/en/login` stays tenant-scoped unless `/en/login` itself is listed.
    #[cfg(feature = "i18n")]
    #[test]
    fn locale_prefix_stripping_is_a_noop_when_routing_disabled() {
        let c = public_paths_config(&["/login"]);
        assert!(!c.i18n.locale_prefix_enabled);
        assert!(!is_public_path("/en/login", &c));
    }

    /// Health/liveness/readiness/startup probes are public without being listed.
    #[test]
    fn health_paths_are_always_public() {
        let c = crate::config::AutumnConfig::default();
        assert!(c.tenancy.public_paths.is_empty());
        assert!(is_public_path(&c.health.path, &c));
        assert!(is_public_path(&c.health.live_path, &c));
        assert!(is_public_path(&c.health.ready_path, &c));
        assert!(is_public_path(&c.health.startup_path, &c));
    }

    /// Probe exemptions match the configured path *exactly* (the probe mounts at
    /// that exact path), so an app's own subroute like `/health/history` is still
    /// tenant-scoped rather than wrongly treated as public.
    #[test]
    fn probe_paths_match_exactly_not_as_prefix() {
        let c = crate::config::AutumnConfig::default();
        assert!(is_public_path("/health", &c));
        assert!(!is_public_path("/health/history", &c));
        assert!(!is_public_path("/live/details", &c));
    }

    /// Empty-string entries in `public_paths` must not exempt every path.
    #[test]
    fn empty_public_path_entry_does_not_exempt_all() {
        let c = public_paths_config(&[""]);
        assert!(!is_public_path("/dashboard", &c));
        assert!(!is_public_path("/secret", &c));
    }

    /// Trailing-slash entries in `public_paths` behave like their unslashed form.
    #[test]
    fn trailing_slash_entry_matches_subtree() {
        let c = public_paths_config(&["/static/"]);
        assert!(is_public_path("/static", &c));
        assert!(is_public_path("/static/css/app.css", &c));
        assert!(!is_public_path("/dashboard", &c));
    }

    /// The actuator prefix is always public so Prometheus scraping is never blocked.
    #[test]
    fn actuator_prefix_is_always_public() {
        let c = crate::config::AutumnConfig::default();
        assert!(is_public_path(&c.actuator.prefix, &c));
        assert!(is_public_path(
            &format!("{}/prometheus", c.actuator.prefix),
            &c
        ));
        assert!(is_public_path(&format!("{}/health", c.actuator.prefix), &c));
    }

    /// A non-canonical actuator prefix (no leading slash, trailing slash) is
    /// exempted at its *mounted* (normalized) path, matching the actuator router.
    #[test]
    fn actuator_prefix_is_normalized_before_exemption() {
        for raw in ["ops/", "/ops/", "/ops", "ops"] {
            let mut c = crate::config::AutumnConfig::default();
            c.actuator.prefix = raw.to_string();
            assert!(
                is_public_path("/ops/prometheus", &c),
                "prefix {raw:?} should exempt the mounted /ops/prometheus path"
            );
            assert!(
                is_public_path("/ops", &c),
                "prefix {raw:?} should exempt the mounted /ops base path"
            );
            assert!(!is_public_path("/dashboard", &c));
        }
    }

    /// A root-mounted actuator (`prefix = "/"`, normalizing to empty) exempts its
    /// actual endpoint paths rather than failing the empty-prefix guard.
    #[test]
    fn root_mounted_actuator_endpoints_are_public() {
        let mut c = crate::config::AutumnConfig::default();
        c.actuator.prefix = "/".to_string();
        c.actuator.prometheus = true;
        // Prometheus + metrics live at root here.
        assert!(is_public_path("/prometheus", &c));
        assert!(is_public_path("/metrics", &c));
        // But the root itself does not exempt the whole app.
        assert!(!is_public_path("/dashboard", &c));
    }

    /// The CSRF token route serves a page that has no session yet, such as a
    /// public edge login page, so it is exempt while CSRF is on. It holds no
    /// tenant data. With CSRF off the route is not mounted and not exempt.
    #[test]
    fn csrf_token_route_is_public_while_csrf_is_on() {
        let path = crate::security::csrf_route::CSRF_PATH;
        let mut c = crate::config::AutumnConfig::default();
        c.security.csrf.enabled = true;
        assert!(is_public_path(path, &c));
        assert!(!is_public_path(&format!("{path}/more"), &c));
        c.security.csrf.enabled = false;
        assert!(!is_public_path(path, &c));
    }

    /// The `OpenAPI`/docs spec path is NOT auto-exempted: its real mounted path
    /// lives in the programmatic `OpenApiConfig`, not `AutumnConfig`, so apps that
    /// want it public under tenancy must list it in `public_paths`.
    #[test]
    fn openapi_path_is_not_auto_exempt() {
        let c = crate::config::AutumnConfig::default();
        assert!(c.openapi_runtime.enabled);
        assert!(!is_public_path(&c.openapi_runtime.path, &c));
        // It becomes public only when explicitly listed.
        let c = public_paths_config(&["/openapi.json"]);
        assert!(is_public_path("/openapi.json", &c));
    }

    /// The `login_redirect` target is always public even if missing from
    /// `public_paths`, preventing an infinite redirect loop.
    #[test]
    fn login_redirect_target_is_always_public() {
        let mut c = crate::config::AutumnConfig::default();
        c.tenancy.login_redirect = Some("/auth/login".to_string());
        assert!(is_public_path("/auth/login", &c));
        // Only the exact target, not adjacent paths.
        assert!(!is_public_path("/auth/login/sso", &c));
    }

    /// A `login_redirect` target carrying a query string is matched by its path
    /// component, so the login page is still exempted and no loop forms.
    #[test]
    fn login_redirect_target_with_query_is_public_by_path() {
        let mut c = crate::config::AutumnConfig::default();
        c.tenancy.login_redirect = Some("/login?next=/dashboard".to_string());
        // The follow-up request arrives as just the path.
        assert!(is_public_path("/login", &c));
        assert!(!is_public_path("/dashboard", &c));
    }

    /// An absolute-URL `login_redirect` target (external `IdP`, or even same-origin)
    /// is NOT auto-exempted: the local path is only made public for relative
    /// targets, since we can't validate the authority here. Same-origin absolute
    /// targets that must be public belong in `public_paths`.
    #[test]
    fn login_redirect_absolute_url_is_not_auto_exempt() {
        let mut c = crate::config::AutumnConfig::default();
        c.tenancy.login_redirect = Some("https://idp.example.com/login".to_string());
        assert!(!is_public_path("/login", &c));

        // Same-origin absolute is likewise not auto-exempted (authority present).
        c.tenancy.login_redirect = Some("https://app.example.com/login".to_string());
        assert!(!is_public_path("/login", &c));

        // Listing it explicitly still works.
        c.tenancy.public_paths = vec!["/login".to_string()];
        assert!(is_public_path("/login", &c));
    }

    /// A bare `"/"` in `public_paths` exempts the root exactly (a common landing
    /// page) and is not silently trimmed away to an empty, never-matching entry.
    #[test]
    fn root_public_path_is_preserved() {
        let c = public_paths_config(&["/"]);
        assert!(is_public_path("/", &c));
        // `/` matches only the root, not every path.
        assert!(!is_public_path("/dashboard", &c));
    }

    /// A misconfigured empty built-in path (e.g. `health.path = ""`) must not
    /// exempt the whole application from tenancy.
    #[test]
    fn empty_builtin_path_does_not_exempt_all() {
        let mut c = crate::config::AutumnConfig::default();
        c.health.path = String::new();
        c.health.live_path = String::new();
        c.health.ready_path = String::new();
        c.health.startup_path = String::new();
        c.actuator.prefix = String::new();
        assert!(!is_public_path("/dashboard", &c));
        assert!(!is_public_path("/", &c));
    }
}
