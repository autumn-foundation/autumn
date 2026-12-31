//! HTTP/3, TLS, ACME and custom domains.

use std::path::PathBuf;

use serde::Deserialize;

use super::defaults::{
    MAX_ACME_DNS_PROPAGATION_TIMEOUT_SECS, default_acme_cache_dir, default_acme_dns_credential,
    default_acme_dns_poll_interval_secs, default_acme_dns_propagation_timeout_secs,
    default_acme_dns_resolvers, default_acme_http_challenge_port, default_acme_renew_before_days,
    default_custom_domains_base_backoff, default_custom_domains_cert_cache,
    default_custom_domains_dir, default_custom_domains_global_per_hour, default_custom_domains_max,
    default_custom_domains_max_backoff, default_custom_domains_per_domain_per_day,
    default_custom_domains_poll_secs, default_tls_handshake_timeout_secs,
    default_tls_reload_interval_secs,
};
use super::error::ConfigError;

/// `[server.http3]`: serve HTTP/3 over QUIC (UDP) beside the TLS listener.
///
/// It needs `[server.tls]`: QUIC uses the same certificate. TCP responses then
/// carry `Alt-Svc`, so browsers try h3 on the next request.
///
/// ```toml
/// [server.http3]
/// enabled = true
/// port = 443                       # UDP port. Default: server.port
/// max_idle_timeout_secs = 30
/// max_concurrent_bidi_streams = 100
/// alt_svc_max_age = 86400
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Http3Config {
    /// Serve HTTP/3. Default: `false`.
    #[serde(default)]
    pub enabled: bool,
    /// The UDP port. `None` (the default) uses the bound TCP port.
    #[serde(default)]
    pub port: Option<u16>,
    /// Close a QUIC connection after this many idle seconds. Default: `30`.
    #[serde(default = "default_http3_max_idle_timeout_secs")]
    pub max_idle_timeout_secs: u64,
    /// Requests in flight on one connection. Default: `100`.
    #[serde(default = "default_http3_max_concurrent_bidi_streams")]
    pub max_concurrent_bidi_streams: u32,
    /// The `ma` (max age, seconds) of the `Alt-Svc` header. Default: `86400`.
    #[serde(default = "default_http3_alt_svc_max_age")]
    pub alt_svc_max_age: u64,
}

pub(super) const fn default_http3_max_idle_timeout_secs() -> u64 {
    30
}

pub(super) const fn default_http3_max_concurrent_bidi_streams() -> u32 {
    100
}

pub(super) const fn default_http3_alt_svc_max_age() -> u64 {
    86_400
}

impl Default for Http3Config {
    fn default() -> Self {
        Self {
            enabled: false,
            port: None,
            max_idle_timeout_secs: default_http3_max_idle_timeout_secs(),
            max_concurrent_bidi_streams: default_http3_max_concurrent_bidi_streams(),
            alt_svc_max_age: default_http3_alt_svc_max_age(),
        }
    }
}

impl Http3Config {
    /// The UDP port: [`port`](Self::port), else `tcp_port`.
    #[must_use]
    pub fn effective_port(&self, tcp_port: u16) -> u16 {
        self.port.unwrap_or(tcp_port)
    }

    /// The `Alt-Svc` header value that advertises h3 on `udp_port`.
    #[must_use]
    pub fn alt_svc_value(&self, udp_port: u16) -> String {
        format!("h3=\":{udp_port}\"; ma={}", self.alt_svc_max_age)
    }

    /// Check the section. A disabled section is not checked.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when h3 is enabled without
    /// `[server.tls]`, or a limit is `0`.
    pub fn validate(&self, tls: Option<&TlsConfig>) -> Result<(), ConfigError> {
        if !self.enabled {
            return Ok(());
        }
        if tls.is_none() {
            return Err(ConfigError::Validation(
                "[server.http3] enabled = true needs [server.tls]: QUIC uses the TLS certificate. \
                 Configure [server.tls], or set enabled = false"
                    .to_owned(),
            ));
        }
        if self.max_idle_timeout_secs == 0 {
            return Err(ConfigError::Validation(
                "[server.http3] max_idle_timeout_secs must be at least 1".to_owned(),
            ));
        }
        if self.max_concurrent_bidi_streams == 0 {
            return Err(ConfigError::Validation(
                "[server.http3] max_concurrent_bidi_streams must be at least 1: with 0, no \
                 request can open"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

/// Direct-HTTPS (native TLS termination) settings (issue #1603).
///
/// Present under `[server.tls]`; when present the server terminates TLS
/// in-process. Both paths point at PEM files: `cert_path` at the leaf
/// certificate followed by any intermediates, `key_path` at the matching
/// private key (PKCS#8, PKCS#1, or SEC1).
///
/// # `autumn.toml` example
///
/// ```toml
/// [server.tls]
/// cert_path = "/etc/autumn/tls/fullchain.pem"
/// key_path = "/etc/autumn/tls/privkey.pem"
/// # optional; how often (seconds) to poll for a renewed cert. Default: 60.
/// reload_interval_secs = 60
/// # optional; per-handshake timeout (seconds). Default: 10.
/// handshake_timeout_secs = 10
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct TlsConfig {
    /// Path to the PEM certificate chain (leaf first, then intermediates).
    ///
    /// Optional so a `[server.tls]` section can instead enable automatic ACME
    /// provisioning (issue #1608) via [`acme`](Self::acme). In static-cert mode
    /// this must be set together with [`key_path`](Self::key_path); in ACME mode
    /// both must be unset. The startup [`validate`](Self::validate) guard
    /// rejects any other combination.
    #[serde(default)]
    pub cert_path: Option<PathBuf>,

    /// Path to the PEM private key matching the leaf certificate. Optional; see
    /// [`cert_path`](Self::cert_path).
    #[serde(default)]
    pub key_path: Option<PathBuf>,

    /// How often, in seconds, the running server polls the certificate and key
    /// files' modification times to pick up an external renewal (e.g. after
    /// `certbot`/ACME writes new files) without a restart. Default: `60`.
    #[serde(default = "default_tls_reload_interval_secs")]
    pub reload_interval_secs: u64,

    /// Maximum time, in seconds, allowed for a single inbound TLS handshake
    /// before the connection is dropped. Bounds a client that opens TCP but
    /// never completes (or starts) the handshake so it cannot park the accept
    /// loop and deny service to everyone else. Default: `10`. A value of `0` is
    /// clamped to `1` second.
    #[serde(default = "default_tls_handshake_timeout_secs")]
    pub handshake_timeout_secs: u64,

    /// Automatic ACME (Let's Encrypt) certificate provisioning + renewal
    /// (issue #1608). When present the server obtains and auto-renews its own
    /// certificate over the ACME HTTP-01 challenge instead of loading a static
    /// cert from disk. Mutually exclusive with
    /// [`cert_path`](Self::cert_path)/[`key_path`](Self::key_path); the startup
    /// [`validate`](Self::validate) guard enforces exactly one mode. The serving
    /// code is gated behind the off-by-default `acme` feature.
    #[serde(default)]
    pub acme: Option<AcmeConfig>,

    /// Mutual-TLS client-certificate verification (issue #1640). When present
    /// with a mode other than [`ClientAuthMode::Off`], the listener requests —
    /// and verifies — a client certificate against the configured CA bundle.
    /// Absent (the default), the handshake is byte-for-byte #1603's
    /// server-only TLS. The serving code is gated behind the same
    /// off-by-default `tls` feature as the listener.
    #[serde(default)]
    pub client_auth: Option<ClientAuthConfig>,

    /// The key-exchange groups that the HTTPS and HTTP/3 listeners accept
    /// (#3881). The default, [`KeyExchange::Hybrid`], puts post-quantum groups
    /// first and keeps classical ones for older clients. Set by
    /// `key_exchange` or `AUTUMN_SERVER__TLS__KEY_EXCHANGE`.
    #[serde(default)]
    pub key_exchange: KeyExchange,
}

/// The key-exchange groups that a TLS listener accepts (#3881).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum KeyExchange {
    /// Post-quantum groups first (`X25519MLKEM768`, `MLKEM1024`,
    /// `SECP256R1MLKEM768`), then classical groups for older clients.
    #[default]
    Hybrid,
    /// Post-quantum groups only. The listener refuses a client that offers no
    /// ML-KEM group. For deployments that must meet NSA CNSA 2.0.
    PostQuantumOnly,
}

impl std::str::FromStr for KeyExchange {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hybrid" => Ok(Self::Hybrid),
            "post_quantum_only" => Ok(Self::PostQuantumOnly),
            other => Err(format!(
                "unknown key_exchange {other:?}; expected \"hybrid\" or \"post_quantum_only\""
            )),
        }
    }
}

impl TlsConfig {
    /// Whether the listener should request a client certificate — i.e. a
    /// `[server.tls.client_auth]` section is present with a mode other than
    /// `off`.
    ///
    /// The bind path keys the whole mTLS wiring on this, so an absent (or
    /// `off`) section takes the identical #1603 code path.
    #[must_use]
    pub fn client_auth_active(&self) -> bool {
        self.client_auth
            .as_ref()
            .is_some_and(|c| c.mode.requests_certificate())
    }
    /// An empty `TlsConfig` used only as the seed for env-var overrides of a
    /// section that was absent from TOML. Both paths are unset (which fails
    /// fast at startup if neither a static cert nor ACME is configured), and the
    /// reload interval takes its default.
    pub(crate) const fn empty_for_env() -> Self {
        Self {
            cert_path: None,
            key_path: None,
            reload_interval_secs: default_tls_reload_interval_secs(),
            handshake_timeout_secs: default_tls_handshake_timeout_secs(),
            acme: None,
            client_auth: None,
            key_exchange: KeyExchange::Hybrid,
        }
    }

    /// Validate the `[server.tls]` wiring before the listener binds.
    ///
    /// Exactly one provisioning mode must be selected:
    /// - **static cert**: both [`cert_path`](Self::cert_path) and
    ///   [`key_path`](Self::key_path) set (and no `[server.tls.acme]`), or
    /// - **ACME**: `[server.tls.acme]` present (and neither path set).
    ///
    /// Every rejection names the offending combination so the operator can act
    /// on it without guesswork.
    ///
    /// # Errors
    ///
    /// Returns a message describing the first problem found.
    pub fn validate(&self) -> Result<(), String> {
        let has_cert = self.cert_path.is_some();
        let has_key = self.key_path.is_some();
        let static_configured = has_cert || has_key;
        let acme_configured = self.acme.is_some();

        match (static_configured, acme_configured) {
            (true, true) => {
                return Err(
                    "[server.tls] sets a static cert_path/key_path AND [server.tls.acme]; \
                     choose exactly one — remove the static cert to use ACME, or remove \
                     [server.tls.acme] to serve the static certificate"
                        .to_owned(),
                );
            }
            (false, false) => {
                return Err(
                    "[server.tls] must configure exactly one of: a static certificate \
                     (cert_path AND key_path) or automatic provisioning ([server.tls.acme] \
                     with domains + contact_email)"
                        .to_owned(),
                );
            }
            (true, false) => {
                if !(has_cert && has_key) {
                    return Err("[server.tls] cert_path and key_path must be set together; \
                         set both, or configure [server.tls.acme] instead"
                        .to_owned());
                }
            }
            (false, true) => {}
        }

        if let Some(acme) = &self.acme {
            acme.validate()?;
        }

        if let Some(client_auth) = &self.client_auth {
            client_auth.validate()?;
        }

        Ok(())
    }
}

/// How hard the listener asks for a client certificate (issue #1640).
///
/// Per listener; a route can additionally demand one via
/// [`ClientAuthConfig::required_paths`] or the `RequireClientCert` layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ClientAuthMode {
    /// No certificate is requested. The handshake is #1603's server-only TLS.
    #[default]
    Off,
    /// A certificate is requested but not demanded. A client that presents one
    /// must pass verification; a client that presents none still connects, and
    /// routes that require mTLS reject it.
    Optional,
    /// A valid certificate is demanded. The handshake fails without one.
    Required,
}

impl ClientAuthMode {
    /// Whether the listener asks the client for a certificate at all.
    #[must_use]
    pub const fn requests_certificate(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Whether a missing certificate fails the handshake.
    #[must_use]
    pub const fn mandates_certificate(self) -> bool {
        matches!(self, Self::Required)
    }

    /// The lowercase tag used in config, logs, and the posture manifest.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Optional => "optional",
            Self::Required => "required",
        }
    }
}

/// Mutual-TLS client-certificate verification (issue #1640). Present under
/// `[server.tls.client_auth]`.
///
/// The trust store is a PEM bundle of one or more client CAs. It hot-reloads on
/// the same poll the server certificate uses, so a CA rotation — ship old+new in
/// one bundle, later drop old — needs no restart and drops no connection.
///
/// # `autumn.toml` example
///
/// ```toml
/// [server.tls.client_auth]
/// mode = "required"                                  # off (default) | optional | required
/// ca_bundle_path = "/etc/autumn/tls/client-ca.pem"   # one or more PEM CAs
/// crl_path = "/etc/autumn/tls/client-ca.crl.pem"     # optional; hot-reloads too
/// required_paths = ["/internal/"]                    # routes that demand a certificate
/// reload_interval_secs = 60
/// ```
///
/// Unlike `cert_path`/`key_path`, these keys have no `AUTUMN_SERVER__TLS__*`
/// env-var override — matching the sibling `[server.tls.acme]` sub-table.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ClientAuthConfig {
    /// Listener-wide requirement level. Default: `off`.
    #[serde(default)]
    pub mode: ClientAuthMode,

    /// Path to the PEM bundle of trusted client CAs. Required whenever
    /// [`mode`](Self::mode) is not `off`. A bundle that is missing, unparseable,
    /// or contains no CERTIFICATE block fails startup.
    #[serde(default)]
    pub ca_bundle_path: Option<PathBuf>,

    /// Optional path to a PEM certificate revocation list issued by a CA in the
    /// bundle. Revocation is checked for the presented client certificate only;
    /// see the deployment guide for the recommended short-lived-certificate
    /// posture. OCSP is not supported.
    #[serde(default)]
    pub crl_path: Option<PathBuf>,

    /// Rooted path prefixes whose routes demand a verified client certificate,
    /// matched against the normalized request path exactly as CSRF exemptions
    /// are. A request reaching one of these over a connection with no verified
    /// certificate is rejected with `403` and the standard JSON error envelope.
    /// With locale-prefixed routing on, `/internal/` also covers `/en/internal/`.
    #[serde(default)]
    pub required_paths: Vec<String>,

    /// How often, in seconds, to poll the CA bundle and CRL modification times
    /// for a rotation. Default: `60`. A value of `0` is clamped to `1` second.
    #[serde(default = "default_tls_reload_interval_secs")]
    pub reload_interval_secs: u64,
}

impl ClientAuthConfig {
    /// Validate the `[server.tls.client_auth]` wiring before the listener binds.
    ///
    /// # Errors
    ///
    /// Returns a message describing the first problem found.
    pub fn validate(&self) -> Result<(), String> {
        if self.mode.requests_certificate() {
            match &self.ca_bundle_path {
                None => {
                    return Err(format!(
                        "[server.tls.client_auth] mode = \"{}\" needs ca_bundle_path — the PEM \
                         bundle of client CAs to verify against",
                        self.mode.as_str()
                    ));
                }
                Some(path) if path.to_str().is_none_or(|p| p.trim().is_empty()) => {
                    return Err(
                        "[server.tls.client_auth] ca_bundle_path is empty; set it to the PEM \
                         bundle of client CAs, or remove the section"
                            .to_owned(),
                    );
                }
                Some(_) => {}
            }
        } else if !self.required_paths.is_empty() {
            return Err(
                "[server.tls.client_auth] lists required_paths but mode = \"off\", so no \
                 certificate is ever requested and those routes would reject every request; \
                 set mode = \"optional\" or \"required\""
                    .to_owned(),
            );
        }

        if self
            .crl_path
            .as_ref()
            .is_some_and(|p| p.to_str().is_none_or(|s| s.trim().is_empty()))
        {
            return Err(
                "[server.tls.client_auth] crl_path is empty; set it to a PEM revocation list, \
                 or remove the key"
                    .to_owned(),
            );
        }

        for path in &self.required_paths {
            if !path.starts_with('/') {
                return Err(format!(
                    "[server.tls.client_auth] required_paths entry `{path}` must be a rooted \
                     path prefix starting with `/`"
                ));
            }
            // The matcher compares a prefix with the normalized request path
            // (`security::path::clean_path`). A prefix that normalization
            // changes (`//`, dot segments, `%2F`) or that holds a route
            // template can never match, so it protects nothing. Refuse it.
            if path.contains(['{', '}']) || crate::security::path::clean_path(path) != *path {
                return Err(format!(
                    "[server.tls.client_auth] required_paths entry `{path}` is not canonical, so it does \
                     not match the normalized request path; write the canonical prefix, such as `/internal/`, with no \
                     `{{}}` templates, encoded slashes or dots, empty segments or dot segments"
                ));
            }
        }

        Ok(())
    }
}

/// Automatic ACME (Let's Encrypt) certificate provisioning settings (issue
/// #1608). Present under `[server.tls.acme]`.
///
/// # Deployment scope
///
/// HTTP-01 ACME here is **single-host**: the challenge-token map is per-process
/// in-memory and certificates are stored on local disk, so behind a load
/// balancer the CA's `:80` validation can hit a replica without the token
/// (→ 404) and non-leader replicas cannot adopt a cert from a non-shared store.
/// Single-replica deployments are fully correct; multi-replica needs a shared
/// token store or DNS-01 (tracked in #1620). Configuring ACME alongside a
/// distributed scheduler backend logs a startup warning.
///
/// # `autumn.toml` example
///
/// ```toml
/// [server.tls.acme]
/// domains = ["app.example.com"]
/// contact_email = "ops@example.com"
/// # optional; "staging" (default), "production", or a custom directory URL.
/// directory = "staging"
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct AcmeConfig {
    /// Domains to include on the issued certificate (SANs). At least one is
    /// required. Wildcards (`*.example.com`) are rejected — they require the
    /// DNS-01 challenge, tracked in issue #1620.
    pub domains: Vec<String>,

    /// Contact email registered with the ACME account (used for expiry
    /// notifications from the CA). Required.
    pub contact_email: String,

    /// Which ACME directory to use. Defaults to Let's Encrypt **staging** on
    /// purpose, so a first run or CI cannot burn the strict production rate
    /// limit before the deployment is known good.
    #[serde(default)]
    pub directory: AcmeDirectory,

    /// Directory that stores the ACME account key and issued certificates.
    /// Default: `config/acme`.
    #[serde(default = "default_acme_cache_dir")]
    pub cache_dir: PathBuf,

    /// Port to serve the HTTP-01 challenge (and the HTTP→HTTPS redirect) on.
    /// The ACME CA always validates HTTP-01 over port 80, so this defaults to
    /// `80`; override it when a front-end forwards `:80` to another port.
    #[serde(default = "default_acme_http_challenge_port")]
    pub http_challenge_port: u16,

    /// Renew the certificate once it has fewer than this many days of validity
    /// left. Default: `30`.
    #[serde(default = "default_acme_renew_before_days")]
    pub renew_before_days: u32,

    /// PEM file holding the root certificate that signs the ACME **directory's
    /// own HTTPS certificate**, for a directory that is not publicly trusted.
    ///
    /// The ACME client speaks HTTPS to the directory and, by default, verifies
    /// it against the **platform trust store** (the host's own installed CA
    /// certificates). That is right for Let's Encrypt — both its staging and its
    /// production API endpoints carry publicly-trusted certificates — and wrong
    /// for a private CA or a [Pebble](https://github.com/letsencrypt/pebble)
    /// test server whose API certificate chains to a root the host does not
    /// know. Point this at that root and the client trusts it *instead of* the
    /// platform store.
    ///
    /// Only the **first** certificate in the file becomes a trust anchor, so
    /// give it the root alone rather than a leaf/intermediate bundle. Setting it
    /// also swaps the platform verifier for a plain path verifier, which on
    /// macOS and Windows means the OS-level policy and revocation checks no
    /// longer apply to this one connection.
    ///
    /// Unset by default, and unnecessary for `directory = "staging"` /
    /// `"production"`. This changes trust for the **ACME control plane only**;
    /// it has no bearing on which certificates browsers accept from your site.
    ///
    /// Like every other `[server.tls.acme]` key, this has no
    /// `AUTUMN_SERVER__TLS__ACME__*` environment override: the section is
    /// configured in `autumn.toml` as a unit. Deliberate, and worth knowing if
    /// the root arrives as a container mount — the path still has to be named in
    /// the config file.
    #[serde(default)]
    pub ca_root_path: Option<PathBuf>,

    /// DNS-01 challenge settings (issue #1620). Present under
    /// `[server.tls.acme.dns]`.
    ///
    /// When set, every authorization in an order is answered over **DNS-01**
    /// instead of HTTP-01, which is the only challenge type a CA will accept for
    /// a **wildcard** identifier — so `domains` may list `*.example.com`. When
    /// absent, issuance stays on #1608's HTTP-01 path and wildcards are rejected.
    #[serde(default)]
    pub dns: Option<AcmeDnsConfig>,

    /// Tenant custom domains (issue #1635). Present under
    /// `[server.tls.acme.custom_domains]`.
    ///
    /// When enabled, tenants connect their own hostnames, each getting its own
    /// verified, per-domain certificate served by SNI. Absent means no tenant
    /// hostname is registrable and SNI selection is unchanged.
    #[serde(default)]
    pub custom_domains: Option<CustomDomainsConfig>,
}

/// `[server.tls.acme.custom_domains]` — tenant-connected hostnames with
/// per-domain ACME certificates (issue #1635).
///
/// The whole feature is config-only: no per-domain entries ever appear here.
/// Domains are registered at runtime through
/// [`CustomDomainRegistry`](crate::custom_domain::CustomDomainRegistry), which
/// is what makes a 1,000-tenant deployment a fixed twenty lines of config.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CustomDomainsConfig {
    /// Turn the feature on. Off by default: enabling it opens an ACME order
    /// path driven by tenant-supplied hostnames.
    #[serde(default)]
    pub enabled: bool,

    /// The ingress hostname tenants CNAME their subdomains at.
    #[serde(default)]
    pub ingress_hostname: Option<String>,

    /// The ingress IPv4 addresses tenants point apex domains at with A records.
    ///
    /// Held as strings and parsed by [`validate`](Self::validate), matching
    /// `[server.tls.acme.dns] resolvers`: a typed address here aborts the
    /// config schema walk that `autumn doctor` and strict-config checking
    /// build on.
    #[serde(default)]
    pub ingress_ipv4: Vec<String>,

    /// The ingress IPv6 addresses, for AAAA records.
    #[serde(default)]
    pub ingress_ipv6: Vec<String>,

    /// Directory holding the domain registry. Default: `config/acme/domains`.
    #[serde(default = "default_custom_domains_dir")]
    pub store_dir: PathBuf,

    /// Most domains this deployment will accept. Default: `1000`.
    #[serde(default = "default_custom_domains_max")]
    pub max_domains: usize,

    /// Certificates held in memory at once. Beyond this, a handshake for a
    /// cold domain re-reads its certificate from the store. Default: `256`.
    #[serde(default = "default_custom_domains_cert_cache")]
    pub cert_cache_size: usize,

    /// ACME orders allowed per domain per day. Default: `5`.
    #[serde(default = "default_custom_domains_per_domain_per_day")]
    pub issuance_per_domain_per_day: u32,

    /// ACME orders allowed across all domains per hour. Default: `50`.
    #[serde(default = "default_custom_domains_global_per_hour")]
    pub issuance_global_per_hour: u32,

    /// First retry delay after a failure; doubles per consecutive failure.
    /// Default: `300` (5 minutes).
    #[serde(default = "default_custom_domains_base_backoff")]
    pub failure_backoff_secs: u64,

    /// Cap on the doubling backoff. Default: `86400` (a day).
    #[serde(default = "default_custom_domains_max_backoff")]
    pub max_failure_backoff_secs: u64,

    /// How often the orchestrator verifies, issues and renews. Default: `60`.
    #[serde(default = "default_custom_domains_poll_secs")]
    pub poll_interval_secs: u64,

    /// Recursive resolvers used to read each domain's ownership TXT record
    /// and to find its zone's authoritative nameservers. Each entry is `IP`
    /// (port 53 implied) or `IP:port`. Default: Cloudflare and Google public
    /// DNS.
    #[serde(default = "default_acme_dns_resolvers")]
    pub resolvers: Vec<String>,
}

impl Default for CustomDomainsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ingress_hostname: None,
            ingress_ipv4: Vec::new(),
            ingress_ipv6: Vec::new(),
            store_dir: default_custom_domains_dir(),
            max_domains: default_custom_domains_max(),
            cert_cache_size: default_custom_domains_cert_cache(),
            issuance_per_domain_per_day: default_custom_domains_per_domain_per_day(),
            issuance_global_per_hour: default_custom_domains_global_per_hour(),
            failure_backoff_secs: default_custom_domains_base_backoff(),
            max_failure_backoff_secs: default_custom_domains_max_backoff(),
            poll_interval_secs: default_custom_domains_poll_secs(),
            resolvers: default_acme_dns_resolvers(),
        }
    }
}

impl CustomDomainsConfig {
    /// Parse [`resolvers`](Self::resolvers) into socket addresses, defaulting a
    /// bare IP to port 53.
    ///
    /// # Errors
    ///
    /// Returns a message naming the first unparseable entry.
    pub fn resolver_addrs(&self) -> Result<Vec<std::net::SocketAddr>, String> {
        self.resolvers
            .iter()
            .map(|entry| parse_resolver_addr("[server.tls.acme.custom_domains]", entry))
            .collect()
    }

    /// A scheme, a port or a path in `ingress_hostname` reaches tenants
    /// verbatim as their CNAME target. The record would be invalid, the
    /// ingress would never resolve, and every subdomain domain would sit at
    /// `pending_dns` with nothing to explain why.
    fn validate_ingress_hostname(&self) -> Result<(), String> {
        #[cfg(feature = "custom-domains")]
        if let Some(raw) = self
            .ingress_hostname
            .as_ref()
            .filter(|h| !h.trim().is_empty())
        {
            let canonical = raw.trim().trim_end_matches('.').to_ascii_lowercase();
            match crate::custom_domain::normalize_hostname(raw) {
                Ok(host) if host == canonical => {}
                Ok(host) => {
                    return Err(format!(
                        "[server.tls.acme.custom_domains] ingress_hostname `{raw}` must be a bare \
                     DNS name (`{host}`): a scheme, port or path cannot be a CNAME target, so \
                     tenants would be given a record that never resolves"
                    ));
                }
                Err(e) => {
                    return Err(format!(
                        "[server.tls.acme.custom_domains] ingress_hostname `{raw}` is not a usable \
                     DNS name: {e}. Tenants are given it as their CNAME target, so every \
                     subdomain would stay at pending_dns"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Validate the custom-domain wiring.
    ///
    /// # Errors
    ///
    /// Returns a message describing the first problem found.
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self
            .ingress_hostname
            .as_ref()
            .is_none_or(|h| h.trim().is_empty())
            && self.ingress_ipv4.is_empty()
            && self.ingress_ipv6.is_empty()
        {
            return Err(
                "[server.tls.acme.custom_domains] needs somewhere for tenants to point DNS: set \
                 ingress_hostname (the CNAME target for tenant subdomains) and/or ingress_ipv4 / \
                 ingress_ipv6 (the A/AAAA records apex domains need). Without one, no tenant can \
                 be given usable DNS instructions and no domain can ever verify"
                    .to_owned(),
            );
        }
        self.validate_ingress_hostname()?;
        for (key, values) in [
            ("ingress_ipv4", &self.ingress_ipv4),
            ("ingress_ipv6", &self.ingress_ipv6),
        ] {
            for value in values {
                let parsed = if key == "ingress_ipv4" {
                    value.trim().parse::<std::net::Ipv4Addr>().is_ok()
                } else {
                    value.trim().parse::<std::net::Ipv6Addr>().is_ok()
                };
                if !parsed {
                    return Err(format!(
                        "[server.tls.acme.custom_domains] {key} entry `{value}` is not a valid \
                         address; a tenant would be given a DNS record that points nowhere"
                    ));
                }
            }
        }
        if self.max_domains == 0 {
            return Err(
                "[server.tls.acme.custom_domains] max_domains must be at least 1; 0 rejects every \
                 registration"
                    .to_owned(),
            );
        }
        if self.cert_cache_size == 0 {
            return Err(
                "[server.tls.acme.custom_domains] cert_cache_size must be at least 1: a zero-sized \
                 cache would re-read every certificate on every handshake"
                    .to_owned(),
            );
        }
        if self.issuance_per_domain_per_day == 0 || self.issuance_global_per_hour == 0 {
            return Err(
                "[server.tls.acme.custom_domains] issuance_per_domain_per_day and \
                 issuance_global_per_hour must both be at least 1; 0 refuses every order and no \
                 domain can ever become active"
                    .to_owned(),
            );
        }
        if self.failure_backoff_secs == 0 {
            return Err(
                "[server.tls.acme.custom_domains] failure_backoff_secs must be at least 1: a zero \
                 backoff retries a permanently broken domain every tick and burns the CA's rate \
                 limits"
                    .to_owned(),
            );
        }
        if self.max_failure_backoff_secs < self.failure_backoff_secs {
            return Err(format!(
                "[server.tls.acme.custom_domains] max_failure_backoff_secs ({}) must be at least \
                 failure_backoff_secs ({}): the cap is applied to the doubling delay, so a smaller \
                 cap silently disables the backoff",
                self.max_failure_backoff_secs, self.failure_backoff_secs
            ));
        }
        if self.poll_interval_secs == 0 {
            return Err(
                "[server.tls.acme.custom_domains] poll_interval_secs must be at least 1; 0 spins \
                 the orchestrator"
                    .to_owned(),
            );
        }
        if self.resolvers.is_empty() {
            return Err(
                "[server.tls.acme.custom_domains] resolvers must list at least one DNS resolver: \
                 without one no ownership TXT record can be read, so no domain can verify"
                    .to_owned(),
            );
        }
        self.resolver_addrs()?;
        Ok(())
    }

    /// The ingress this deployment tells tenants to point at.
    ///
    /// A hostname or address that does not parse is dropped here;
    /// [`validate`](Self::validate) has already refused the configuration, so
    /// the app never reaches this with a bad value.
    #[cfg(feature = "custom-domains")]
    #[must_use]
    pub fn ingress(&self) -> crate::custom_domain::ExpectedIngress {
        crate::custom_domain::ExpectedIngress {
            hostname: self
                .ingress_hostname
                .as_ref()
                .and_then(|h| crate::custom_domain::normalize_hostname(h).ok()),
            ipv4: self
                .ingress_ipv4
                .iter()
                .filter_map(|a| a.trim().parse().ok())
                .collect(),
            ipv6: self
                .ingress_ipv6
                .iter()
                .filter_map(|a| a.trim().parse().ok())
                .collect(),
        }
    }
}

impl AcmeConfig {
    /// Validate the ACME wiring: at least one non-wildcard domain and a
    /// non-empty contact email.
    ///
    /// # Errors
    ///
    /// Returns a message describing the first problem found.
    pub fn validate(&self) -> Result<(), String> {
        if self.domains.is_empty() {
            return Err(
                "[server.tls.acme] domains must list at least one domain to request a \
                 certificate for"
                    .to_owned(),
            );
        }
        if self.contact_email.trim().is_empty() {
            return Err(
                "[server.tls.acme] contact_email must be set (the ACME CA requires an account \
                 contact for expiry notifications)"
                    .to_owned(),
            );
        }
        if self.http_challenge_port == 0 {
            return Err(
                "[server.tls.acme] http_challenge_port must not be 0: port 0 binds an ephemeral \
                 OS-assigned port that the ACME HTTP-01 validator (which always connects on port \
                 80) can never reach, so every issuance fails. Use 80, or the port a front-end \
                 forwards `:80` to"
                    .to_owned(),
            );
        }
        // `renew_before_days` is compared with the issued certificate's remaining validity, and
        // public CAs (Let's Encrypt) issue ~90-day certificates. At 90 or more a fresh certificate
        // is already due, so the hourly loop would reorder every tick until the CA rate-limits.
        if self.renew_before_days >= 90 {
            return Err(format!(
                "[server.tls.acme] renew_before_days ({}) must be less than 90: it is compared \
                 against the issued certificate's remaining validity, and publicly-trusted CAs \
                 (e.g. Let's Encrypt) issue certificates that live at most ~90 days. A value >= \
                 the certificate lifetime keeps the cert perpetually inside its renew-before \
                 window, so the renewal loop would order a fresh certificate every hour and burn \
                 the CA's rate limits. Use a smaller value (default 30)",
                self.renew_before_days
            ));
        }
        if let Some(path) = &self.ca_root_path
            && path.to_str().is_none_or(|p| p.trim().is_empty())
        {
            return Err(
                "[server.tls.acme] ca_root_path is set but blank: either remove it (to use the \
                 platform trust store, which is correct for Let's Encrypt staging and \
                 production) or point it at the PEM root that signs your ACME directory's HTTPS \
                 certificate"
                    .to_owned(),
            );
        }
        for (index, domain) in self.domains.iter().enumerate() {
            let trimmed = domain.trim();
            if trimmed.is_empty() {
                return Err(format!(
                    "[server.tls.acme] domains must not contain blank entries (entry at index \
                     {index} is empty or whitespace-only)"
                ));
            }
            // A wildcard can only be validated over DNS-01, so it needs `[server.tls.acme.dns]`;
            // its shape is checked here instead of failing as an opaque CA rejection mid-issuance.
            if trimmed.contains('*') {
                if self.dns.is_none() {
                    return Err(format!(
                        "[server.tls.acme] wildcard domain `{trimmed}` needs the DNS-01 \
                         challenge: an ACME CA will not validate a wildcard identifier over \
                         HTTP-01. Add a [server.tls.acme.dns] section naming your DNS provider \
                         (and the credentials-store key holding its API token), or list explicit \
                         hostnames instead"
                    ));
                }
                let Some(base) = trimmed.strip_prefix("*.") else {
                    return Err(format!(
                        "[server.tls.acme] domain `{trimmed}` is not a usable wildcard: a \
                         wildcard SAN must be written as `*.` followed by the base domain (e.g. \
                         `*.myapp.com`) — a `*` anywhere else is not matched by any client"
                    ));
                };
                if base.is_empty() || base.contains('*') {
                    return Err(format!(
                        "[server.tls.acme] domain `{trimmed}` is not a usable wildcard: exactly \
                         one leading `*.` is allowed and the base domain after it must be \
                         non-empty (e.g. `*.myapp.com`)"
                    ));
                }
            }
            // The entry is used untrimmed as the certificate SAN, the placeholder `CertId` and the
            // ACME `Identifier::Dns`, so padding requests a different name. Reject it rather than
            // trim, so the config says exactly what is requested.
            if domain != trimmed {
                return Err(format!(
                    "[server.tls.acme] domain `{domain}` (entry at index {index}) has leading or \
                     trailing whitespace: the entry is used verbatim as the certificate's SAN and \
                     as the ACME order's DNS identifier, so the padded value would be requested \
                     as-is. Write it as `{trimmed}`"
                ));
            }
        }
        if let Some(dns) = &self.dns {
            dns.validate()?;
        }
        if let Some(custom) = &self.custom_domains {
            custom.validate()?;
        }
        Ok(())
    }

    /// Whether the configured certificate would cover `host`.
    ///
    /// Applies RFC 6125 wildcard matching across every entry in
    /// [`domains`](Self::domains), so a `*.myapp.com` SAN covers
    /// `tenant42.myapp.com` but not the apex and not a deeper label. Used by
    /// `autumn doctor` to check a `tenancy.base_domain` against the certificate
    /// (issue #1620).
    #[must_use]
    pub fn covers_host(&self, host: &str) -> bool {
        self.domains.iter().any(|san| san_covers_host(san, host))
    }
}

/// DNS-01 challenge settings for wildcard (and multi-replica) ACME issuance
/// (issue #1620). Present under `[server.tls.acme.dns]`.
///
/// # Secrets never live here
///
/// This section names a **credential reference**, never a token. The provider's
/// API credential is read from the encrypted credentials store
/// (`autumn credentials edit`, `config/credentials/<env>.toml.enc`) under the
/// [`credential`](Self::credential) key, or from the documented environment
/// variables. There is deliberately no field to hold a token, and the section is
/// `deny_unknown_fields`, so an `api_token = "..."` written into `autumn.toml`
/// is a **load-time error** rather than a plaintext secret that silently works.
///
/// # `autumn.toml` example
///
/// ```toml
/// [server.tls.acme]
/// domains = ["myapp.com", "*.myapp.com"]
/// contact_email = "ops@myapp.com"
/// directory = "production"
///
/// [server.tls.acme.dns]
/// provider = "cloudflare"
/// # optional; the credentials-store key holding the token. Default: "acme_dns".
/// credential = "acme_dns"
/// ```
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AcmeDnsConfig {
    /// Which DNS provider writes the `_acme-challenge` TXT records.
    pub provider: AcmeDnsProvider,

    /// Key in the encrypted credentials store holding this provider's
    /// credential. Default: `acme_dns`. Never the credential itself.
    #[serde(default = "default_acme_dns_credential")]
    pub credential: String,

    /// How long, in seconds, to wait for a published TXT record to become
    /// visible on every configured resolver before failing the order.
    /// Default: `300`.
    #[serde(default = "default_acme_dns_propagation_timeout_secs")]
    pub propagation_timeout_secs: u64,

    /// Seconds between propagation probes. Default: `5`.
    #[serde(default = "default_acme_dns_poll_interval_secs")]
    pub poll_interval_secs: u64,

    /// Resolvers queried to confirm propagation. Each entry is `IP` (port 53
    /// implied) or `IP:port`. Default: Cloudflare and Google public DNS.
    #[serde(default = "default_acme_dns_resolvers")]
    pub resolvers: Vec<String>,

    /// The hook program for [`AcmeDnsProvider::Exec`], as an **argv array**
    /// (never a shell string). Autumn appends `present|cleanup`, the record
    /// FQDN, and the TXT value as three further arguments, so nothing is
    /// interpolated into a shell. Required for `exec`, rejected for every other
    /// provider.
    #[serde(default)]
    pub command: Vec<String>,
}

impl AcmeDnsConfig {
    /// Parse [`resolvers`](Self::resolvers) into socket addresses, defaulting a
    /// bare IP to port 53.
    ///
    /// # Errors
    ///
    /// Returns a message naming the first unparseable entry.
    pub fn resolver_addrs(&self) -> Result<Vec<std::net::SocketAddr>, String> {
        self.resolvers
            .iter()
            .map(|entry| parse_resolver_addr("[server.tls.acme.dns]", entry))
            .collect()
    }

    /// Validate the DNS-01 wiring.
    ///
    /// # Errors
    ///
    /// Returns a message describing the first problem found.
    pub fn validate(&self) -> Result<(), String> {
        if self.credential.trim().is_empty() {
            return Err(
                "[server.tls.acme.dns] credential must name the key in the encrypted \
                 credentials store that holds the DNS provider's API credential (run \
                 `autumn credentials edit`). It is a key NAME, never the token itself"
                    .to_owned(),
            );
        }
        match self.provider {
            AcmeDnsProvider::Exec => {
                if self
                    .command
                    .first()
                    .is_some_and(|program| !program.trim().is_empty() && program != program.trim())
                {
                    return Err(format!(
                        "[server.tls.acme.dns] command's program `{}` has leading or trailing \
                         whitespace: it is passed to the OS verbatim, so the padded value would \
                         fail to execute. Write it without the padding",
                        self.command[0]
                    ));
                }
                if self.command.first().is_none_or(|p| p.trim().is_empty()) {
                    return Err(
                        "[server.tls.acme.dns] provider = \"exec\" requires a non-empty `command` \
                         argv array (e.g. command = [\"/usr/local/bin/dns-hook\"]); autumn appends \
                         `present`/`cleanup`, the record FQDN and the TXT value as further \
                         arguments"
                            .to_owned(),
                    );
                }
            }
            AcmeDnsProvider::Cloudflare | AcmeDnsProvider::Route53 => {
                if !self.command.is_empty() {
                    return Err(format!(
                        "[server.tls.acme.dns] command is set but provider is \"{}\": the command \
                         would never run. Remove it, or set provider = \"exec\" to use the \
                         external-hook escape hatch",
                        self.provider.as_str()
                    ));
                }
            }
        }
        if self.propagation_timeout_secs == 0 {
            return Err(
                "[server.tls.acme.dns] propagation_timeout_secs must not be 0: a zero budget \
                 fails every order before a freshly-written TXT record could ever be visible. \
                 Use the default (300) or a larger value for a slow-propagating zone"
                    .to_owned(),
            );
        }
        if self.poll_interval_secs == 0 {
            return Err(
                "[server.tls.acme.dns] poll_interval_secs must not be 0: it would busy-loop the \
                 configured resolvers. Use the default (5)"
                    .to_owned(),
            );
        }
        if self.propagation_timeout_secs > MAX_ACME_DNS_PROPAGATION_TIMEOUT_SECS {
            return Err(format!(
                "[server.tls.acme.dns] propagation_timeout_secs ({}) must be at most {}: the wait \
                 is computed as an instant `now + timeout`, and an unbounded value overflows that \
                 and panics the renewal task, leaving the self-signed placeholder served \
                 indefinitely. An hour is far past any real provider's propagation time",
                self.propagation_timeout_secs, MAX_ACME_DNS_PROPAGATION_TIMEOUT_SECS
            ));
        }
        if self.poll_interval_secs > self.propagation_timeout_secs {
            return Err(format!(
                "[server.tls.acme.dns] poll_interval_secs ({}) is greater than \
                 propagation_timeout_secs ({}): the record would be probed once and the wait \
                 would time out without ever re-checking. Lower poll_interval_secs",
                self.poll_interval_secs, self.propagation_timeout_secs
            ));
        }
        if self.resolvers.is_empty() {
            return Err(
                "[server.tls.acme.dns] resolvers must list at least one DNS resolver to confirm \
                 TXT propagation against (default: 1.1.1.1:53 and 8.8.8.8:53)"
                    .to_owned(),
            );
        }
        self.resolver_addrs()?;
        Ok(())
    }
}

/// Parse one `resolvers` entry of `section` into a socket address,
/// defaulting a bare IP address to port 53.
pub(super) fn parse_resolver_addr(
    section: &str,
    entry: &str,
) -> Result<std::net::SocketAddr, String> {
    let trimmed = entry.trim();
    if let Ok(addr) = trimmed.parse::<std::net::SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return Ok(std::net::SocketAddr::new(ip, 53));
    }
    Err(format!(
        "{section} resolvers entry `{entry}` is not a resolver address: write it as an IP \
         (`1.1.1.1`, port 53 implied) or `IP:port` (`1.1.1.1:53`). Hostnames are not accepted — \
         resolving the resolver would defeat the purpose of the DNS check"
    ))
}

/// Which DNS provider writes the ACME DNS-01 `_acme-challenge` TXT records.
///
/// The curated set is deliberately small; [`Exec`](Self::Exec) is the documented
/// escape hatch for everything else (RFC 2136 via `nsupdate`, a registrar CLI, a
/// webhook shim).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AcmeDnsProvider {
    /// Cloudflare DNS, via the v4 REST API with a scoped API token.
    Cloudflare,
    /// Amazon Route 53, via `ChangeResourceRecordSets` with `SigV4` credentials.
    Route53,
    /// An operator-provided hook program — the escape hatch for any other
    /// provider.
    Exec,
}

impl AcmeDnsProvider {
    /// The provider's stable config spelling (also used in health details).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cloudflare => "cloudflare",
            Self::Route53 => "route53",
            Self::Exec => "exec",
        }
    }
}

impl std::fmt::Display for AcmeDnsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a certificate SAN entry covers `host`, using RFC 6125 wildcard rules.
///
/// A `*.example.com` SAN covers exactly one label — `tenant1.example.com` but
/// neither `a.b.example.com` nor the bare apex `example.com`. Matching is
/// case-insensitive and tolerates a trailing dot on `host`.
///
/// Used by `autumn doctor` to tell an operator that their `tenancy.base_domain`
/// is not covered by the configured certificate (issue #1620).
#[must_use]
pub fn san_covers_host(san: &str, host: &str) -> bool {
    let san = san.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if san.is_empty() || host.is_empty() {
        return false;
    }
    let Some(suffix) = san.strip_prefix("*.") else {
        return san == host;
    };
    if suffix.is_empty() {
        return false;
    }
    // Exactly one label may stand in for the `*`: strip the suffix and require
    // what remains to be a single non-empty, dot-free label.
    let Some(label) = host
        .strip_suffix(&suffix)
        .and_then(|prefix| prefix.strip_suffix('.'))
    else {
        return false;
    };
    !label.is_empty() && !label.contains('.')
}

/// Which ACME directory endpoint to provision against.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AcmeDirectory {
    /// Let's Encrypt **staging** (the default): untrusted certificates, but
    /// generous rate limits — safe for first runs and CI.
    #[default]
    Staging,
    /// Let's Encrypt production: trusted certificates, strict rate limits.
    Production,
    /// A custom ACME directory URL (e.g. a private CA or a pebble test server).
    Custom {
        /// The directory URL (e.g. `https://acme.example.com/directory`).
        url: String,
    },
}
