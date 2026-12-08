//! The `[tenancy]` section.

use serde::Deserialize;

/// Row-level multi-tenancy configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct TenancyConfig {
    /// Whether row-level multi-tenancy is enabled.
    #[serde(default)]
    pub enabled: bool,

    /// Where the tenant ID comes from: `"session"` (default), `"jwt"`,
    /// `"subdomain"` or `"header"`. `"header"` needs
    /// [`header_trust`](Self::header_trust).
    #[serde(default = "default_tenancy_source")]
    pub source: String,

    /// Header name to lookup if source is "header". Default: "x-tenant-id".
    #[serde(default = "default_tenancy_header_name")]
    pub header_name: String,

    /// Who can set the tenant header when `source = "header"`. No default:
    /// `"header"` without it does not start. See [`TenantHeaderTrust`].
    #[serde(default)]
    pub header_trust: Option<TenantHeaderTrust>,

    /// Session key to lookup if source is "session". Default: "`tenant_id`".
    #[serde(default = "default_tenancy_session_key")]
    pub session_key: String,

    /// JWT claim to lookup if source is "jwt". Default: "`tenant_id`".
    #[serde(default = "default_tenancy_jwt_claim")]
    pub jwt_claim: String,

    /// JWT secret key used to verify the JWT signature.
    ///
    /// Stored as a [`secrecy::SecretString`] so the raw value is redacted
    /// from `Debug` output and zeroized on drop. Call
    /// [`secrecy::ExposeSecret::expose_secret`] at the point of use.
    #[serde(default)]
    pub jwt_secret: Option<secrecy::SecretString>,

    /// Expected JWT issuer to validate.
    #[serde(default)]
    pub jwt_issuer: Option<String>,

    /// Expected JWT audience (`aud` claim) to validate.
    /// When set, audience checking is enabled; when `None`, audience checking
    /// is skipped for backward compatibility.
    #[serde(default)]
    pub jwt_audience: Option<String>,

    /// Optional base domain for subdomain tenancy.
    #[serde(default)]
    pub base_domain: Option<String>,

    /// Request paths that bypass tenant resolution entirely, so they remain
    /// reachable without a tenant (e.g. `/login`, `/signup`, static assets).
    ///
    /// Matching is exact or slash-delimited prefix: `/login` matches `/login`
    /// and `/login/sso` but not `/login-admin`. The configured health check
    /// path is always treated as public regardless of this list.
    #[serde(default)]
    pub public_paths: Vec<String>,

    /// Where to redirect when a non-public request has no valid tenant.
    ///
    /// When set, a missing/unauthenticated tenant on a protected path returns a
    /// 302 redirect here instead of a raw 401 — friendlier for browser `SaaS`
    /// logins. When `None`, the underlying authorization error is returned.
    #[serde(default)]
    pub login_redirect: Option<String>,

    /// Soft per-tenant memory quota, in bytes, for in-process tenant cells.
    /// `0` disables the quota (unlimited).
    #[serde(default)]
    pub quota_bytes: usize,

    /// Maximum number of resident tenant cells; least-recently-used cells are
    /// evicted above this. `0` = unbounded.
    #[serde(default)]
    pub max_cells: usize,

    /// Evict a tenant cell whose last access exceeds this many seconds.
    /// `0` = disabled.
    #[serde(default)]
    pub idle_ttl_secs: u64,

    /// The most requests of one tenant in flight at the same time (issue
    /// #3072). More get `503` with `Retry-After`. `0` (the default) sets no
    /// limit. Compare `server.max_concurrent_requests`, the limit for all
    /// tenants together.
    #[serde(default)]
    pub max_concurrent_requests: usize,

    /// The most database connections that one tenant's requests hold at the
    /// same time (issue #3072). More get `503`. `0` (the default) sets no
    /// limit.
    #[serde(default)]
    pub max_db_connections: usize,
}

pub(super) fn default_tenancy_source() -> String {
    "session".to_string()
}

/// Who can set the tenant header (`tenancy.header_trust`).
///
/// The header lets the sender select the tenant. The app must name the
/// senders it trusts.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TenantHeaderTrust {
    /// Accept the header only from a peer address in
    /// `security.trusted_proxies.ranges`. Other peers get `403`.
    /// `trusted_hops` does not count. The proxy must authenticate the user,
    /// set the header, and remove the client's copy.
    TrustedProxy,
    /// Accept the header from any client. **Unsafe:** the client selects its
    /// tenant. Use it only when the app checks tenant membership itself.
    AnyClient,
}

impl std::str::FromStr for TenantHeaderTrust {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "trusted_proxy" => Ok(Self::TrustedProxy),
            "any_client" => Ok(Self::AnyClient),
            _ => Err(()),
        }
    }
}

pub(super) fn default_tenancy_header_name() -> String {
    "x-tenant-id".to_string()
}

pub(super) fn default_tenancy_session_key() -> String {
    "tenant_id".to_string()
}

pub(super) fn default_tenancy_jwt_claim() -> String {
    "tenant_id".to_string()
}

impl Default for TenancyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            source: default_tenancy_source(),
            header_name: default_tenancy_header_name(),
            header_trust: None,
            session_key: default_tenancy_session_key(),
            jwt_claim: default_tenancy_jwt_claim(),
            jwt_secret: None,
            jwt_issuer: None,
            jwt_audience: None,
            base_domain: None,
            public_paths: Vec::new(),
            login_redirect: None,
            quota_bytes: 0,
            max_cells: 0,
            idle_ttl_secs: 0,
            max_concurrent_requests: 0,
            max_db_connections: 0,
        }
    }
}

// ── Resilience configuration ───────────────────────────────────────────────
