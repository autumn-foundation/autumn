//! Trusted host checks and their policy.

use std::sync::Arc;

use crate::config::AutumnConfig;
use crate::state::AppState;
use axum::response::IntoResponse;
use http::{Request, StatusCode};
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::guard_layers::probe_bypass_paths;

/// A server-only marker: the transport proved the request's host.
///
/// The iroh serve path sets it when the request's authority is the node's own
/// endpoint id: the handshake proved that the caller dialed that key. A
/// client cannot set a request extension, so it cannot take this path.
#[cfg(feature = "iroh")]
#[derive(Debug, Clone, Copy)]
pub struct TransportVerifiedHost;

/// Whether the transport proved the host of `req`. See
/// [`TransportVerifiedHost`].
#[cfg(feature = "iroh")]
pub fn transport_verified_host<B>(req: &Request<B>) -> bool {
    req.extensions().get::<TransportVerifiedHost>().is_some()
}

/// Whether the transport proved the host of `req`. Always `false` without
/// the `iroh` feature.
#[cfg(not(feature = "iroh"))]
pub const fn transport_verified_host<B>(_req: &Request<B>) -> bool {
    false
}

/// Decide whether `req` clears the trusted-host policy, returning the rejection
/// response when it does not.
///
/// Shared by [`TrustedHostService`] and — through it — every ingress path, so
/// the decision lives in exactly one place. Returns `None` for "let it
/// through", which is the overwhelmingly common answer and costs no allocation
/// at all: the host is borrowed from the request unless it carries an ASCII
/// uppercase letter (see [`normalize_trusted_host`]).
pub(super) fn trusted_host_rejection<B>(
    req: &Request<B>,
    policy: &TrustedHostPolicy,
) -> Option<axum::response::Response> {
    let path = req.uri().path();
    if (req.method() == http::Method::GET || req.method() == http::Method::HEAD)
        && policy.probe_bypass_paths.contains(path)
    {
        return None;
    }
    let authority = req.uri().authority().map(http::uri::Authority::as_str);
    let host_header = req
        .headers()
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok());
    let raw_host = authority.or(host_header);
    let parsed_host = raw_host.and_then(extract_host_without_port);
    let host = parsed_host.and_then(normalize_trusted_host);
    let host_source_present = raw_host.is_some();
    if host.is_none() && !host_source_present && policy.allow_missing_host {
        return None;
    }
    if transport_verified_host(req) {
        return None;
    }
    // A build render (`autumn build`, an ISR refresh) is made in process and
    // carries no `Host`. Only server code can attach the marker, so a client
    // request can never take this branch.
    if !host_source_present
        && req
            .extensions()
            .get::<crate::static_gen::RenderDeadlineExempt>()
            .is_some()
    {
        return None;
    }
    if host.as_deref().is_some_and(|host| policy.allows_host(host)) {
        return None;
    }
    tracing::warn!(host = ?host, "trusted host rejected request");
    let body = crate::error::problem_details_json_string(
        StatusCode::BAD_REQUEST,
        "Invalid Host header",
        None,
        None,
        None,
        None,
        true,
    );
    Some(
        (
            StatusCode::BAD_REQUEST,
            [(http::header::CONTENT_TYPE, "application/problem+json")],
            body,
        )
            .into_response(),
    )
}

/// Normalise a parsed host for trusted-host matching: strip trailing dots,
/// then ASCII-lowercase. `None` when nothing is left.
///
/// Borrows when the host is already in that form — browsers send a lowercase,
/// dot-free host, so that is the per-request case — and copies only a host
/// that actually carries an ASCII uppercase letter. Lowercasing neither adds
/// nor removes a `.`, so trimming first yields exactly the string that
/// lowercasing first would, which is how the rules in
/// [`TrustedHostPolicy::from_config`] are normalised.
pub(super) fn normalize_trusted_host(host: &str) -> Option<std::borrow::Cow<'_, str>> {
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return None;
    }
    Some(if host.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(host.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(host)
    })
}

/// Tower [`Layer`](tower::Layer) enforcing [`TrustedHostPolicy`] on the ingress
/// path.
///
/// This used to be an `axum::middleware::from_fn` closure. It is a hand-rolled
/// service now because `from_fn` `Box::pin`s the future of whatever it wraps —
/// one heap allocation per request, sized by everything the wrapped async block
/// captures across its `.await`, which for a layer this far out is the whole
/// downstream continuation — plus a `self.inner.clone()` that deep-clones the
/// erased stack beneath it. Neither cost depended on whether a request was
/// actually rejected (issue #2214).
#[derive(Clone, Debug)]
pub struct TrustedHostLayer {
    policy: Arc<TrustedHostPolicy>,
}

impl TrustedHostLayer {
    pub(crate) fn new(policy: TrustedHostPolicy) -> Self {
        Self {
            policy: Arc::new(policy),
        }
    }
}

impl<S> tower::Layer<S> for TrustedHostLayer {
    type Service = TrustedHostService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TrustedHostService {
            inner,
            policy: Arc::clone(&self.policy),
        }
    }
}

/// Tower [`Service`](tower::Service) produced by [`TrustedHostLayer`].
#[derive(Clone, Debug)]
pub struct TrustedHostService<S> {
    inner: S,
    /// Shared: each request clones the service.
    policy: Arc<TrustedHostPolicy>,
}

impl<S, ReqBody> tower::Service<Request<ReqBody>> for TrustedHostService<S>
where
    S: tower::Service<Request<ReqBody>, Response = axum::response::Response>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = crate::middleware::short_circuit::ShortCircuitFuture<S::Future>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        use crate::middleware::short_circuit::ShortCircuitFuture;
        trusted_host_rejection(&req, &self.policy).map_or_else(
            || ShortCircuitFuture::forward(self.inner.call(req)),
            ShortCircuitFuture::short_circuit,
        )
    }
}

pub fn extract_host_without_port(header: &str) -> Option<&str> {
    let host = header.trim();
    if host.is_empty() {
        return None;
    }
    if host.starts_with('[') {
        let end = host.find(']')?;
        let literal = host.get(1..end)?;
        if literal.is_empty() || literal.parse::<std::net::IpAddr>().is_err() {
            return None;
        }

        let remainder = host.get(end + 1..)?;
        if remainder.is_empty() {
            return Some(literal);
        }

        let maybe_port = remainder.strip_prefix(':')?;
        if !maybe_port.is_empty() && maybe_port.chars().all(|c| c.is_ascii_digit()) {
            return Some(literal);
        }

        return None;
    }
    let Some((candidate, maybe_port)) = host.rsplit_once(':') else {
        return Some(host);
    };
    if candidate.contains(':') {
        // unbracketed IPv6 literal; keep host verbatim
        return Some(host);
    }
    if !maybe_port.is_empty()
        && maybe_port.chars().all(|c| c.is_ascii_digit())
        && !candidate.is_empty()
    {
        Some(candidate)
    } else {
        None
    }
}

#[derive(Clone, Debug)]
pub struct TrustedHostPolicy {
    rules: Arc<Vec<String>>,
    allow_any: bool,
    allow_missing_host: bool,
    pub(super) probe_bypass_paths: Arc<std::collections::HashSet<String>>,
    /// Where a hostname that no static rule matches is looked up (#2657).
    ///
    /// A tenant's connected hostname is never in `[security.trusted_hosts]
    /// hosts` — that is the point of the feature — so without this the
    /// trusted-host layer answers `400 Invalid Host header` before tenancy
    /// resolution runs, and custom domains work only with `hosts = ["*"]`.
    ///
    /// Read late, not captured, because the registry is published at bind
    /// time, after the router is built. `None` for a policy built without a
    /// state (the MCP unit tests); an app that does not enable custom domains
    /// publishes no registry, so the lookup finds nothing.
    #[cfg(feature = "custom-domains")]
    custom_domains: Option<crate::state::LateExtensions>,
}

impl TrustedHostPolicy {
    pub fn from_config(config: &AutumnConfig) -> Self {
        let mut rules: Vec<String> = config
            .security
            .trusted_hosts
            .hosts
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .map(|h| h.trim_end_matches('.').to_owned())
            .filter(|h| !h.is_empty())
            .collect();
        let is_production = matches!(config.profile.as_deref(), Some("prod" | "production"));
        if !is_production {
            rules.extend(
                ["localhost", "127.0.0.1", "::1"]
                    .into_iter()
                    .map(std::borrow::ToOwned::to_owned),
            );
        }
        let allow_any = rules.iter().any(|h| h == "*");
        let probe_bypass_paths = probe_bypass_paths(config).into_iter().collect();
        Self {
            rules: Arc::new(rules),
            allow_any,
            allow_missing_host: !is_production,
            probe_bypass_paths: Arc::new(probe_bypass_paths),
            #[cfg(feature = "custom-domains")]
            custom_domains: None,
        }
    }

    /// [`from_config`](Self::from_config), plus the app state that publishes
    /// the custom-domain registry (#2657).
    ///
    /// Every ingress policy is built this way. The state is read per request,
    /// so a domain connected — or offboarded — while the app runs takes effect
    /// without a restart.
    #[cfg_attr(not(feature = "custom-domains"), allow(unused_variables))]
    pub(crate) fn from_config_with_state(config: &AutumnConfig, state: &AppState) -> Self {
        Self {
            #[cfg(feature = "custom-domains")]
            custom_domains: Some(state.late_extensions()),
            ..Self::from_config(config)
        }
    }

    /// Whether a request carrying no usable `Host` is allowed through. Mirrors
    /// `trusted_host_rejection`'s missing-host branch for callers (e.g. the MCP
    /// envelope) that enforce the policy outside [`TrustedHostService`].
    ///
    /// Only the `mcp` feature consumes this today; gated so default-feature
    /// builds don't flag it as dead code.
    #[cfg(feature = "mcp")]
    pub const fn allows_missing_host(&self) -> bool {
        self.allow_missing_host
    }

    pub fn allows_host(&self, host: &str) -> bool {
        if self.allow_any {
            return true;
        }
        let matches_rule = self.rules.iter().any(|rule| {
            rule.strip_prefix('.').map_or_else(
                || host == rule,
                |suffix| {
                    host == suffix
                        || host
                            .strip_suffix(suffix)
                            .is_some_and(|prefix| prefix.ends_with('.'))
                },
            )
        });
        matches_rule || self.is_connected_domain(host)
    }

    /// Is `host` a tenant custom domain this deployment serves right now?
    ///
    /// Only after the static rules miss, so the common path stays a slice
    /// comparison. Only a *servable* (`active`) domain passes, which is the
    /// rule SNI already applies at the handshake: a registration stuck at
    /// `pending_dns` must not become a way past host validation.
    #[cfg(not(feature = "custom-domains"))]
    #[allow(clippy::unused_self)]
    fn is_connected_domain(&self, _host: &str) -> bool {
        false
    }

    #[cfg(feature = "custom-domains")]
    fn is_connected_domain(&self, host: &str) -> bool {
        self.custom_domains.as_ref().is_some_and(|extensions| {
            extensions
                .get::<Arc<crate::custom_domain::CustomDomainRegistry>>()
                .is_some_and(|registry| registry.is_servable(host))
        })
    }
}
