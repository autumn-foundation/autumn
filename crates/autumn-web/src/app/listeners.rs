//! Listeners: TCP, TLS, HTTP/3, ACME, custom domains and Unix sockets.

#[cfg(feature = "http3")]
use crate::config::AutumnConfig;
#[cfg(feature = "acme")]
use crate::state::AppState;

/// Bind the configured TCP address — or adopt the listening socket a
/// predecessor handed over during an in-place upgrade (issue #1674).
///
/// Adopting is what makes the cutover connectionless-loss-free: the socket is
/// never closed and re-opened, so a connection queued on it while both builds
/// are alive is served by whichever one accepts it. Exits (rather than falling
/// back to `bind`) if an inherited socket turns out to be unusable: the
/// predecessor still holds the real one and is still serving, so a successor
/// that cannot adopt must abandon the upgrade, not race it for the port.
pub(super) async fn bind_or_adopt_tcp_listener(addr: &str) -> tokio::net::TcpListener {
    #[cfg(all(unix, feature = "upgrade"))]
    {
        if let Some(inherited) = crate::upgrade::adopt_inherited_listener() {
            match tokio::net::TcpListener::from_std(inherited) {
                Ok(listener) => {
                    // The socket is the predecessor's, so a `server.host` /
                    // `server.port` change in this build does not take effect.
                    if let Ok(bound) = listener.local_addr()
                        && bound.to_string() != addr
                    {
                        tracing::warn!(
                            inherited = %bound,
                            configured = %addr,
                            "the inherited listening socket does not match this build's \
                             configured address; an in-place upgrade cannot change where the \
                             app listens — restart the process to apply it"
                        );
                    }
                    return listener;
                }
                Err(e) => {
                    tracing::error!("Failed to adopt the inherited listening socket: {e}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
            }
        }
        // Handed a socket we could not adopt: binding instead would collide with
        // the predecessor still serving the address, or, with an ephemeral port,
        // succeed elsewhere and release the predecessor away from the address
        // clients use.
        if crate::upgrade::handoff_requested() {
            tracing::error!(
                "refusing to start: this build was handed the previous build's listening \
                 socket but could not adopt it (see the error above). The previous build \
                 keeps serving"
            );
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }
    }
    match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!(addr = %addr, "Failed to bind: {e}");
            // `process::exit` skips `on_shutdown`: stop a managed postmaster first.
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }
    }
}

/// A bound network listener for the server, abstracting over the transport.
///
/// `run()` binds one of these based on `config.server.unix_socket`: a TCP
/// listener on `host:port` (the default) or a Unix domain socket (local
/// daemon mode). The two carry different connect-info types, so the serve
/// task is spawned per-variant.
pub(super) enum BoundListener {
    /// TCP listener on `host:port`.
    Tcp(tokio::net::TcpListener),
    /// Unix domain socket listener (local daemon transport).
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
    /// TLS-terminating listener on `host:port` (direct HTTPS, issue #1603).
    #[cfg(feature = "tls")]
    Tls(crate::tls::TlsListener),
}

/// Bind a TLS-terminating listener over `tcp`, loading and validating the
/// configured certificate and key (fail-fast on any problem).
#[cfg(feature = "tls")]
pub(super) fn build_tls_listener(
    tcp: tokio::net::TcpListener,
    cfg: &crate::config::TlsConfig,
    shutdown: tokio_util::sync::CancellationToken,
) -> Result<
    (
        crate::tls::TlsListener,
        crate::tls::CertReloader,
        Option<crate::tls::client_auth::ClientTrustReloader>,
        crate::tls::ServerTlsParts,
    ),
    crate::tls::TlsError,
> {
    let provider = crate::tls::crypto_provider_for(cfg.key_exchange);
    // Only static-cert mode reaches here, and the pre-bind
    // `TlsConfig::validate()` guarantees it sets both paths.
    let cert_path = cfg
        .cert_path
        .as_deref()
        .expect("validated: static [server.tls] sets cert_path");
    let key_path = cfg
        .key_path
        .as_deref()
        .expect("validated: static [server.tls] sets key_path");
    // One call, so the reload baseline is stat'd before the certificate is
    // loaded: a renewal landing in that gap must read as a change on the next
    // poll, not as the baseline (which would serve the superseded certificate
    // until the following renewal).
    let (resolver, reload) = crate::tls::CertReloader::load(
        cert_path.to_path_buf(),
        key_path.to_path_buf(),
        std::sync::Arc::clone(&provider),
        crate::tls::now_unix(),
        // A zero interval would busy-loop; clamp to at least one second.
        std::time::Duration::from_secs(cfg.reload_interval_secs.max(1)),
    )?;
    let (client_verifier, client_reload) = build_client_auth(cfg, &provider)?;
    // One set of parts, so an HTTP/3 listener serves the same certificate.
    let parts = crate::tls::ServerTlsParts {
        provider,
        resolver: resolver as std::sync::Arc<dyn rustls::server::ResolvesServerCert>,
        client_verifier,
    };
    let server_config = parts.tcp_config()?;
    // A zero handshake timeout would drop every connection; clamp to one second.
    let handshake_timeout = std::time::Duration::from_secs(cfg.handshake_timeout_secs.max(1));
    let listener = crate::tls::TlsListener::new(tcp, server_config, handshake_timeout, shutdown);
    Ok((listener, reload, client_reload, parts))
}

/// The boot step for `[server.http3]`: bind it when it is enabled and a TLS
/// listener is bound on TCP. `Ok(None)` when h3 is off or there is no TLS
/// listener (for example on a Unix socket).
#[cfg(feature = "http3")]
pub(super) fn bind_http3_at_boot(
    config: &AutumnConfig,
    parts: Option<crate::tls::ServerTlsParts>,
    tcp_addr: Option<std::net::SocketAddr>,
) -> Result<Option<(crate::http3::Http3Listener, crate::http3::AltSvcLayer)>, String> {
    match (parts, tcp_addr) {
        (Some(parts), Some(tcp_addr)) if config.server.http3.enabled => {
            bind_http3_listener(config, tcp_addr, &parts).map(Some)
        }
        _ => Ok(None),
    }
}

/// Wait for the h3 task when the TCP server ends, and log how it ended. The
/// TCP result is the server's result: an h3 failure does not stop the drain.
#[cfg(feature = "http3")]
pub(super) async fn await_http3_task(task: Option<tokio::task::JoinHandle<std::io::Result<()>>>) {
    if let Some(task) = task {
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::error!(error = %e, "HTTP/3 listener failed"),
            Err(e) => tracing::error!(error = %e, "HTTP/3 listener task failed"),
        }
    }
}

/// Bind the `[server.http3]` UDP listener next to the TLS listener on
/// `tcp_addr`, and build the `Alt-Svc` layer for its port.
#[cfg(feature = "http3")]
pub(super) fn bind_http3_listener(
    config: &AutumnConfig,
    tcp_addr: std::net::SocketAddr,
    parts: &crate::tls::ServerTlsParts,
) -> Result<(crate::http3::Http3Listener, crate::http3::AltSvcLayer), String> {
    let h3 = &config.server.http3;
    let udp_addr = std::net::SocketAddr::new(tcp_addr.ip(), h3.effective_port(tcp_addr.port()));
    let handshake = config
        .server
        .tls
        .as_ref()
        .map_or(10, |tls| tls.handshake_timeout_secs);
    let settings = crate::http3::Http3Settings::from_config(
        h3,
        &crate::http_server::HttpLimits::from(&config.server.http),
    )
    .with_handshake_timeout(std::time::Duration::from_secs(handshake))
    // In-flight requests get the same budget as over TCP: the drain watchdog's.
    .with_drain_grace(std::time::Duration::from_secs(
        config.server.shutdown_timeout_secs,
    ));
    let tls = parts.quic_config().map_err(|e| e.to_string())?;
    let listener =
        crate::http3::Http3Listener::bind(udp_addr, tls, settings).map_err(|e| e.to_string())?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    let alt_svc =
        crate::http3::AltSvcLayer::for_port(h3, bound.port()).map_err(|e| e.to_string())?;
    tracing::info!(udp = %bound, "HTTP/3 listening");
    Ok((listener, alt_svc))
}

/// The mTLS wiring `build_client_auth` hands back: the verifier the listener
/// enforces, and the reloader that rotates its trust store. Both `None` when
/// client auth is off.
#[cfg(feature = "tls")]
pub(super) type ClientAuthWiring = (
    Option<std::sync::Arc<dyn rustls::server::danger::ClientCertVerifier>>,
    Option<crate::tls::client_auth::ClientTrustReloader>,
);

/// Build the mTLS client-certificate verifier and its trust-store reloader from
/// `[server.tls.client_auth]` (issue #1640).
///
/// `(None, None)` — the identical #1603 server-only path — whenever the section
/// is absent or `mode = "off"`. Any problem with the bundle or CRL is returned
/// so the caller fails fast at boot with the path in the message.
#[cfg(feature = "tls")]
pub(super) fn build_client_auth(
    cfg: &crate::config::TlsConfig,
    provider: &std::sync::Arc<rustls::crypto::CryptoProvider>,
) -> Result<ClientAuthWiring, crate::tls::TlsError> {
    if !cfg.client_auth_active() {
        return Ok((None, None));
    }
    // `client_auth_active()` is true only for a present section with a mode
    // other than `off`, and `ClientAuthConfig::validate()` (run pre-bind)
    // guarantees such a section names a bundle.
    let client_auth = cfg
        .client_auth
        .as_ref()
        .expect("validated: an active client_auth section is present");
    let bundle = client_auth
        .ca_bundle_path
        .clone()
        .expect("validated: an active client_auth section sets ca_bundle_path");
    let (verifier, reloader) = crate::tls::client_auth::ClientTrustReloader::load(
        bundle,
        client_auth.crl_path.clone(),
        client_auth.mode,
        std::sync::Arc::clone(provider),
        // A zero interval would busy-loop; clamp to at least one second.
        std::time::Duration::from_secs(client_auth.reload_interval_secs.max(1)),
    )?;
    Ok((Some(verifier), Some(reloader)))
}

/// Carries the ACME challenge-listener + renewal-task wiring from the bind path
/// to the sibling tasks spawned once `server_shutdown` exists.
#[cfg(feature = "acme")]
pub(super) struct AcmeBindState {
    pub(super) renewal_task: crate::acme::renewal::AcmeRenewalTask,
    pub(super) tokens: crate::acme::challenge::Http01Tokens,
    pub(super) http_challenge_port: u16,
    pub(super) https_port: u16,
    /// Whether DNS-01 is configured. Decides whether a failure to bind the
    /// challenge/redirect port is fatal (HTTP-01) or a warning (DNS-01, where
    /// the CA never connects to this host).
    pub(super) dns01: bool,
    /// The tenant custom-domain wiring (#1635), present exactly when
    /// `[server.tls.acme.custom_domains] enabled = true`.
    pub(super) custom_domains: Option<CustomDomainBindState>,
    /// The mTLS trust-store reloader (#1640), present exactly when
    /// `[server.tls.client_auth]` is active. Spawned beside the ACME renewal
    /// task, so a CA rotation lands without a restart on this arm too.
    pub(super) client_trust_reload: Option<crate::tls::client_auth::ClientTrustReloader>,
}

/// Everything the custom-domain orchestrator needs, built at bind time so the
/// SNI resolver and the loop share one registry and one certificate cache.
#[cfg(feature = "acme")]
pub(super) struct CustomDomainBindState {
    registry: std::sync::Arc<crate::custom_domain::CustomDomainRegistry>,
    cache: std::sync::Arc<crate::custom_domain::CustomDomainCertCache>,
    store: std::sync::Arc<crate::acme::store::FsAcmeStore>,
    provider: std::sync::Arc<rustls::crypto::CryptoProvider>,
    config: crate::config::CustomDomainsConfig,
    /// The enclosing `[server.tls.acme]`, so the per-domain issuer orders on
    /// the SAME account and directory as the deployment's own certificate.
    acme: crate::config::AcmeConfig,
}

/// Build a TLS listener for ACME mode: serve a stored certificate if one is
/// present, else a self-signed placeholder so `:443` binds immediately. The
/// returned [`AcmeBindState`] carries everything the renewal task and challenge
/// listener need.
#[cfg(feature = "acme")]
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one bind-time assembly of the ACME listener, its store, its \
              placeholder and the custom-domain registry; splitting it would \
              only scatter the ordering these steps depend on"
)]
pub(super) async fn build_acme_tls_listener(
    tcp: tokio::net::TcpListener,
    tls_cfg: &crate::config::TlsConfig,
    acme_cfg: &crate::config::AcmeConfig,
    tenancy_base_domain: Option<&str>,
    credentials: &crate::credentials::CredentialsStore,
    https_port: u16,
    status: Option<crate::acme::renewal::AcmeStatus>,
    shutdown: tokio_util::sync::CancellationToken,
) -> Result<
    (
        crate::tls::TlsListener,
        AcmeBindState,
        crate::tls::ServerTlsParts,
    ),
    String,
> {
    use crate::acme::store::{AcmeStore, CertId, FsAcmeStore};

    let provider = crate::tls::crypto_provider_for(tls_cfg.key_exchange);
    let cert_id = CertId::from_domains(&acme_cfg.domains);
    let directory_label = crate::acme::directory_label(&acme_cfg.directory);
    let store: std::sync::Arc<dyn AcmeStore> = std::sync::Arc::new(FsAcmeStore::new(
        acme_cfg.cache_dir.clone(),
        directory_label,
    ));
    let status = status.unwrap_or_default();

    // Prefer a valid stored certificate; fall back to a self-signed placeholder
    // so the port comes up while the first issuance runs in the background.
    let (initial, serving_stored_cert) = match store.load_cert(&cert_id).await {
        Ok(Some(stored)) => match crate::tls::certified_key_from_pem(
            stored.chain_pem.as_bytes(),
            stored.key_pem.as_bytes(),
            &provider,
        ) {
            Ok(ck) => {
                if let Ok(not_after) =
                    crate::tls::leaf_not_after_from_pem(stored.chain_pem.as_bytes())
                {
                    status.set_cert_not_after(not_after);
                }
                (ck, true)
            }
            Err(e) => {
                tracing::warn!(
                    "stored ACME certificate is unusable ({e}); serving a self-signed \
                     placeholder until the renewal task issues a real one"
                );
                (acme_placeholder_key(&acme_cfg.domains, &provider)?, false)
            }
        },
        Ok(None) => (acme_placeholder_key(&acme_cfg.domains, &provider)?, false),
        Err(e) => {
            tracing::warn!(
                "failed to read the stored ACME certificate ({e}); serving a self-signed \
                 placeholder"
            );
            (acme_placeholder_key(&acme_cfg.domains, &provider)?, false)
        }
    };

    let resolver = std::sync::Arc::new(crate::tls::ReloadableCertResolver::new(initial));

    // Tenant custom domains (#1635): the registry loads from disk before the
    // listener binds, so a restart serves every connected domain from the first
    // request. The SNI resolver wraps the deployment's own resolver.
    let custom_domains = match acme_cfg.custom_domains.as_ref() {
        Some(cd_cfg) if cd_cfg.enabled => {
            let reserved = custom_domain_reserved_names(acme_cfg, tenancy_base_domain);
            let registry = std::sync::Arc::new(
                crate::custom_domain::CustomDomainRegistry::new(
                    std::sync::Arc::new(crate::custom_domain::FsCustomDomainStore::new(
                        cd_cfg.store_dir.clone(),
                    )),
                    cd_cfg.max_domains,
                )
                .with_reserved(reserved),
            );
            match registry.load().await {
                // The store logs each record it skipped. `register` then
                // refuses new domains until the files are fixed (#2654).
                Ok(count) => tracing::info!(count, "loaded tenant custom domains"),
                // Not fatal to the deployment, whose own certificate still
                // serves. An empty index cannot tell whether a hostname is owned,
                // so `register` refuses until a load succeeds.
                Err(e) => tracing::error!(
                    "failed to load the tenant custom-domain registry: {e}; connected domains will \
                     not route and no new domain can be connected until this is fixed and the \
                     process restarted"
                ),
            }
            Some(CustomDomainBindState {
                registry,
                cache: std::sync::Arc::new(crate::custom_domain::CustomDomainCertCache::new(
                    cd_cfg.cert_cache_size,
                )),
                store: std::sync::Arc::new(FsAcmeStore::new(
                    acme_cfg.cache_dir.clone(),
                    crate::acme::directory_label(&acme_cfg.directory),
                )),
                provider: std::sync::Arc::clone(&provider),
                config: cd_cfg.clone(),
                acme: acme_cfg.clone(),
            })
        }
        _ => None,
    };

    let cert_resolver: std::sync::Arc<dyn rustls::server::ResolvesServerCert> =
        custom_domains.as_ref().map_or_else(
            || {
                std::sync::Arc::clone(&resolver)
                    as std::sync::Arc<dyn rustls::server::ResolvesServerCert>
            },
            |cd| {
                std::sync::Arc::new(
                    crate::custom_domain::SniCertResolver::new(
                        std::sync::Arc::clone(&resolver),
                        acme_cfg.domains.clone(),
                        std::sync::Arc::clone(&cd.registry),
                        std::sync::Arc::clone(&cd.cache),
                    )
                    // A domain not in the bounded cache loads its certificate here.
                    .with_source(std::sync::Arc::new(
                        crate::acme::tenant_domains::FsSniCertSource::new(
                            std::sync::Arc::clone(&cd.store),
                            std::sync::Arc::clone(&provider),
                        ),
                    )),
                )
            },
        );
    // Client auth applies however the server certificate is provisioned
    // (#1640). Without it, `client_auth mode = "required"` on ACME would never
    // request a client certificate: it would fail open.
    let (client_verifier, client_reload) =
        build_client_auth(tls_cfg, &provider).map_err(|e| e.to_string())?;
    // One set of parts, so an HTTP/3 listener serves the same certificate.
    let parts = crate::tls::ServerTlsParts {
        provider: std::sync::Arc::clone(&provider),
        resolver: cert_resolver,
        client_verifier,
    };
    let server_config = parts.tcp_config().map_err(|e| e.to_string())?;
    let handshake_timeout = std::time::Duration::from_secs(tls_cfg.handshake_timeout_secs.max(1));
    let listener = crate::tls::TlsListener::new(tcp, server_config, handshake_timeout, shutdown);

    let tokens = crate::acme::challenge::Http01Tokens::new();
    // `[server.tls.acme.dns]` selects DNS-01, the only challenge a CA validates
    // for a wildcard (#1620). Built at bind time so a bad provider credential
    // fails startup, not an order 30 days later.
    let dns = build_dns_challenge(acme_cfg, credentials)?;
    let renewal_task = crate::acme::renewal::AcmeRenewalTask {
        resolver,
        provider,
        store,
        cert_id,
        tokens: tokens.clone(),
        status,
        config: acme_cfg.clone(),
        serving_stored_cert,
        // Filled in at the renewal spawn site once the scheduler coordinator has
        // been built and any distributed → in-process fallback is known.
        leadership_degraded: false,
        renew_window_misconfigured: std::sync::atomic::AtomicBool::new(false),
        dns,
        // Filled in at the renewal spawn site, where `AppState` (and so the
        // operator alerter) is in scope.
        recovery: None,
    };
    Ok((
        listener,
        AcmeBindState {
            renewal_task,
            tokens,
            http_challenge_port: acme_cfg.http_challenge_port,
            https_port,
            dns01: acme_cfg.dns.is_some(),
            custom_domains,
            client_trust_reload: client_reload,
        },
        parts,
    ))
}

/// The multi-replica ACME warning for this deployment, or `None` when the
/// scheduler backend says the deployment is single-replica.
///
/// One condition guards two distinct hazards, and DNS-01 only removes the
/// first:
///
/// 1. The HTTP-01 token map is per-process, so behind a load balancer the CA's
///    `:80` request can land on a replica that never minted the token (404).
/// 2. The certificate store is local disk, so replicas that did not win the
///    renewal lease never see the issued certificate and keep serving the
///    self-signed placeholder.
///
/// DNS-01 proves control through a TXT record, which retires (1) — but it does
/// not distribute certificates, so (2) still mis-serves TLS on every replica
/// but the leader. Warn either way; only the text differs (issue #1620).
///
/// The `sqlite` backend coordinates processes on **one** host (issue #1907), so
/// hazard (2) does not apply: every process reads the same `cache_dir` on the
/// same disk. Hazard (1) still does, because the token map is per-process — so
/// it gets its own, narrower message, and DNS-01 clears it entirely.
///
/// Keyed off the *configured* backend (operator intent) rather than the built
/// coordinator, so the warning still fires when `coordinator_from_config` fell
/// back to in-process after a Postgres error — exactly the case where the fleet
/// is multi-replica but this process degraded.
#[cfg(feature = "acme")]
pub(super) const fn acme_fleet_warning(
    backend: crate::config::SchedulerBackend,
    dns01: bool,
) -> Option<&'static str> {
    if !backend.is_fleet_distributed() {
        return None;
    }
    if matches!(backend, crate::config::SchedulerBackend::Sqlite) {
        if dns01 {
            // DNS-01 needs no :80 challenge, and the store is already shared.
            return None;
        }
        return Some(
            "ACME HTTP-01 validation is not safe across the processes scheduler.backend = \
             \"sqlite\" coordinates: the token store is per-process, so a proxy may route the \
             CA's :80 challenge to a process without the token (404). The certificate store is \
             not at risk — every process on the host reads the same [server.tls.acme] \
             cache_dir. Serve ACME from one process, terminate TLS at the proxy, or use DNS-01 \
             (#1620)",
        );
    }
    Some(if dns01 {
        "ACME DNS-01 issuance is fleet-safe, but the on-disk certificate store is not: only \
         the replica holding the renewal lease writes the issued certificate, and the others \
         cannot adopt it from a non-shared store, so they keep serving the self-signed \
         placeholder. Run ACME on a single host, or point [server.tls.acme] cache_dir at \
         storage every replica shares (#1620)"
    } else {
        "ACME HTTP-01 validation is not fleet-safe with the local on-disk token store: behind \
         a load balancer the CA's :80 challenge may reach a replica without the token (404), \
         and non-leader replicas cannot adopt issued certificates from a non-shared store. Run \
         ACME on a single host, or terminate TLS at a shared proxy. DNS-01 removes the :80 \
         hazard but not the store one, so it needs a shared [server.tls.acme] cache_dir too \
         (#1620)"
    })
}

/// Build the DNS-01 challenge wiring for `[server.tls.acme.dns]`, if configured.
///
/// The provider credential is read from the encrypted credentials store (or the
/// documented `AUTUMN_ACME_DNS_*` environment variables) — never from
/// `autumn.toml`, which has no field that could hold one. A missing or blank
/// credential is an error **here**, at bind time, rather than a failed order
/// discovered when the certificate is already near expiry (issue #1620).
#[cfg(feature = "acme")]
pub(super) fn build_dns_challenge(
    acme_cfg: &crate::config::AcmeConfig,
    credentials: &crate::credentials::CredentialsStore,
) -> Result<Option<crate::acme::renewal::DnsChallenge>, String> {
    use crate::acme::dns;

    let Some(dns_cfg) = acme_cfg.dns.as_ref() else {
        return Ok(None);
    };
    let resolvers = dns_cfg.resolver_addrs()?;
    let credential = dns::DnsCredential::resolve(dns_cfg, credentials, &dns::process_env);
    // Bound the provider API and each DNS probe so a black-holed endpoint cannot park the renewal
    // loop past the already-bounded propagation wait.
    let transport: std::sync::Arc<dyn dns::http::HttpTransport> = std::sync::Arc::new(
        dns::http::ReqwestTransport::new(std::time::Duration::from_secs(30))?,
    );
    let provider = dns::build_provider(dns_cfg, &credential, transport)?;
    Ok(Some(crate::acme::renewal::DnsChallenge {
        provider,
        lookup: std::sync::Arc::new(dns::resolver::UdpDnsLookup::new(
            std::time::Duration::from_secs(5),
        )),
        resolvers,
        propagation_timeout: std::time::Duration::from_secs(dns_cfg.propagation_timeout_secs),
        poll_interval: std::time::Duration::from_secs(dns_cfg.poll_interval_secs),
    }))
}

/// Build a `CertifiedKey` from a fresh self-signed placeholder for `domains`.
#[cfg(feature = "acme")]
pub(super) fn acme_placeholder_key(
    domains: &[String],
    provider: &rustls::crypto::CryptoProvider,
) -> Result<std::sync::Arc<rustls::sign::CertifiedKey>, String> {
    let placeholder = crate::acme::renewal::self_signed_placeholder(domains)?;
    crate::tls::certified_key_from_pem(
        placeholder.chain_pem.as_bytes(),
        placeholder.key_pem.as_bytes(),
        provider,
    )
}

/// Build the ACME renewal failure reporter: dispatch each failure as an
/// [`ErrorEvent`](crate::reporting::ErrorEvent) to the registered reporter chain
/// on a detached task, so failures reach Sentry/etc. when configured (failures
/// also always log via `tracing` inside the loop).
#[cfg(all(feature = "acme", feature = "error-reporting"))]
pub(super) fn make_acme_reporter(
    reporters: Vec<std::sync::Arc<dyn crate::reporting::ErrorReporter>>,
) -> crate::acme::renewal::ReporterFn {
    std::sync::Arc::new(move |message: String| {
        if reporters.is_empty() {
            return;
        }
        let reporters = reporters.clone();
        tokio::spawn(async move {
            let event = crate::reporting::ErrorEvent {
                status: axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                message,
                problem_type: None,
                request_id: None,
                route: Some("acme-renewal".to_owned()),
                method: None,
                panic: None,
                capsule: None,
            };
            for reporter in &reporters {
                reporter.report(&event).await;
            }
        });
    })
}

/// The scheduled-operation name ACME renewal alerts are keyed on. Stable: the
/// trigger and its recovery must share it, or the recovery cannot clear the
/// outstanding alert.
#[cfg(feature = "acme")]
pub(super) const ACME_RENEWAL_TASK_NAME: &str = "acme-renewal";

/// Wrap `inner` so every ACME failure ALSO raises #1610's
/// `scheduled_task_failure` operator alert.
///
/// Composition rather than replacement: the error-reporting chain (Sentry et al)
/// still sees the failure, and the alerter is an independent destination an
/// operator actually watches.
#[cfg(feature = "acme")]
pub(super) fn compose_acme_alert_reporter(
    inner: crate::acme::renewal::ReporterFn,
    state: &AppState,
) -> crate::acme::renewal::ReporterFn {
    let state = state.clone();
    std::sync::Arc::new(move |message: String| {
        crate::alerts::notify_scheduled_task_failure(&state, ACME_RENEWAL_TASK_NAME, &message);
        inner(message);
    })
}

/// The hostnames custom-domain registration must never claim: the
/// deployment's own ACME domains, the tenancy base domain, and the ingress
/// hostname.
///
/// Shared by the TLS bind path and the one-shot `autumn db retention` path so
/// the two registries agree on what is reserved (#2652).
#[cfg(feature = "acme")]
pub(super) fn custom_domain_reserved_names(
    acme_cfg: &crate::config::AcmeConfig,
    tenancy_base_domain: Option<&str>,
) -> Vec<String> {
    // Reserve everything this deployment already serves. The operator's wildcard already points
    // those hosts here, so a tenant registering one would verify, issue, and capture its traffic.
    let mut reserved = acme_cfg.domains.clone();
    reserved.extend(tenancy_base_domain.map(ToOwned::to_owned));
    // The ingress hostname already resolves here, so registering it needs no DNS change at all. It
    // may live in a separate zone not covered by `domains`, so reserve it explicitly.
    if let Some(cd_cfg) = acme_cfg.custom_domains.as_ref() {
        reserved.extend(cd_cfg.ingress_hostname.clone());
    }
    reserved
}

/// Install the custom-domain retention pruner for a one-shot
/// `autumn db retention` run (#2652).
///
/// The `dyn CustomDomainPruner` extension is normally installed by
/// [`spawn_custom_domain_task`] on the TLS bind path, which a one-shot run
/// never takes — without this the `custom_domains` dataset always reported
/// "custom domains are not enabled". The pruner carries no ACME issuer:
/// pruning only touches the registry and the certificate store, so no order
/// is placed and no CA is contacted.
#[cfg(feature = "acme")]
pub(super) async fn install_custom_domain_retention_pruner(
    acme: Option<&crate::config::AcmeConfig>,
    tenancy_base_domain: Option<&str>,
    state: &AppState,
    migrate: bool,
) {
    let Some(acme_cfg) = acme else {
        return;
    };
    let Some(cd_cfg) = acme_cfg.custom_domains.as_ref() else {
        return;
    };
    if !cd_cfg.enabled {
        return;
    }
    let registry = std::sync::Arc::new(
        crate::custom_domain::CustomDomainRegistry::new(
            std::sync::Arc::new(crate::custom_domain::FsCustomDomainStore::new(
                cd_cfg.store_dir.clone(),
            )),
            cd_cfg.max_domains,
        )
        .with_reserved(custom_domain_reserved_names(acme_cfg, tenancy_base_domain)),
    );
    // A report (`--dry-run` or no flag) must write nothing: `load` gives a
    // pre-token record its ownership token, which also resets its status and
    // registration time — the very fields retention eligibility is judged on.
    // Only a purge, which is about to write anyway, runs the boot migration.
    let loaded = if migrate {
        registry.load().await
    } else {
        registry.load_without_migration().await
    };
    match loaded {
        Ok(count) => tracing::info!(count, "loaded tenant custom domains"),
        // Not fatal to the deployment, whose own certificate still serves. `prune` refuses on an
        // empty index, since it cannot tell which hostnames are owned.
        Err(e) => tracing::error!(
            "failed to load the tenant custom-domain registry: {e}; the custom_domains \
             retention dataset will refuse to prune until this is fixed"
        ),
    }
    let store = std::sync::Arc::new(crate::acme::store::FsAcmeStore::new(
        acme_cfg.cache_dir.clone(),
        crate::acme::directory_label(&acme_cfg.directory),
    ));
    let pruner = crate::acme::tenant_domains::PruneOnlyCustomDomainPruner {
        registry,
        cache: std::sync::Arc::new(crate::custom_domain::CustomDomainCertCache::new(
            cd_cfg.cert_cache_size,
        )),
        certs: std::sync::Arc::clone(&store) as std::sync::Arc<dyn crate::acme::store::AcmeStore>,
        limiter: std::sync::Arc::new(crate::custom_domain::IssuanceLimiter::new(
            cd_cfg.issuance_per_domain_per_day,
            cd_cfg.issuance_global_per_hour,
            cd_cfg.failure_backoff_secs,
            cd_cfg.max_failure_backoff_secs,
        )),
        cert_store_paths: Some(store),
        // The deployment's own certificate shares this store and has no
        // registry record; naming it keeps the retention prune from deleting
        // the certificate the listener is serving.
        retained_cert_ids: std::iter::once(
            crate::acme::store::CertId::from_domains(&acme_cfg.domains)
                .as_str()
                .to_owned(),
        )
        .collect(),
        reporter: make_custom_domain_reporter(state),
        recovery: Some(make_custom_domain_recovery(state)),
    };
    state
        .insert_extension(std::sync::Arc::new(pruner)
            as std::sync::Arc<dyn crate::custom_domain::CustomDomainPruner>);
}

/// Build the issuance limiter and register the `custom_domains` health
/// indicator over it, so health reports the budget the task spends.
#[cfg(feature = "acme")]
pub(super) fn register_custom_domain_health(
    state: &AppState,
    registry: &std::sync::Arc<crate::custom_domain::CustomDomainRegistry>,
    config: &crate::config::CustomDomainsConfig,
) -> std::sync::Arc<crate::custom_domain::IssuanceLimiter> {
    let limiter = std::sync::Arc::new(crate::custom_domain::IssuanceLimiter::new(
        config.issuance_per_domain_per_day,
        config.issuance_global_per_hour,
        config.failure_backoff_secs,
        config.max_failure_backoff_secs,
    ));
    if let Err(e) = state.health_indicator_registry.register(
        "custom_domains",
        crate::actuator::IndicatorGroup::HealthOnly,
        std::sync::Arc::new(
            crate::custom_domain::CustomDomainHealthIndicator::new(std::sync::Arc::clone(registry))
                .with_limiter(std::sync::Arc::clone(&limiter)),
        ),
    ) {
        tracing::warn!("{e}");
    }
    limiter
}

/// Publish the custom-domain registry and spawn its orchestrator (#1635).
///
/// The registry goes into `AppState` so tenancy resolution can route a
/// connected `Host`; the health indicator and the retention pruner are
/// registered from the same handles the loop mutates, so the three can never
/// disagree about a domain's state.
#[cfg(feature = "acme")]
pub(super) fn spawn_custom_domain_task(
    bind_state: CustomDomainBindState,
    tokens: crate::acme::challenge::Http01Tokens,
    coordinator: std::sync::Arc<dyn crate::scheduler::SchedulerCoordinator>,
    leadership_degraded: bool,
    state: &AppState,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let CustomDomainBindState {
        registry,
        cache,
        store,
        provider,
        config,
        acme,
    } = bind_state;

    state.insert_extension(std::sync::Arc::clone(&registry));
    let limiter = register_custom_domain_health(state, &registry, &config);

    let issuer = std::sync::Arc::new(crate::acme::tenant_domains::AcmeDomainIssuer::new(
        acme.clone(),
        std::sync::Arc::clone(&store) as std::sync::Arc<dyn crate::acme::store::AcmeStore>,
        tokens,
    ));
    let task = std::sync::Arc::new(crate::acme::tenant_domains::CustomDomainTask {
        registry,
        cache,
        certs: std::sync::Arc::clone(&store) as std::sync::Arc<dyn crate::acme::store::AcmeStore>,
        provider,
        // `validate` already refused an unparseable entry at boot.
        verifier: std::sync::Arc::new(crate::custom_domain::SystemDomainVerifier::new(
            config.resolver_addrs().unwrap_or_default(),
        )),
        issuer,
        limiter,
        ingress: config.ingress(),
        renew_before_days: acme.renew_before_days,
        // A per-domain failure raises the scheduled-task alert (#1610) naming the domain and tenant.
        reporter: make_custom_domain_reporter(state),
        recovery: Some(make_custom_domain_recovery(state)),
        coordinator,
        leadership_degraded,
        cert_store_paths: Some(store),
        // The deployment's own certificate shares this store and has no
        // registry record; naming it keeps the retention prune from deleting
        // the certificate the listener is serving.
        retained_cert_ids: std::iter::once(
            crate::acme::store::CertId::from_domains(&acme.domains)
                .as_str()
                .to_owned(),
        )
        .collect(),
    });

    // Install only the retention half, the same type `autumn db retention` installs (#2652).
    state.insert_extension(std::sync::Arc::new(task.pruner())
        as std::sync::Arc<dyn crate::custom_domain::CustomDomainPruner>);

    let interval = std::time::Duration::from_secs(config.poll_interval_secs.max(1));
    tokio::spawn(async move {
        task.run(interval, shutdown).await;
    });
}

/// The reporter a custom-domain failure is dispatched through.
#[cfg(feature = "acme")]
pub(super) fn make_custom_domain_reporter(
    state: &AppState,
) -> crate::acme::tenant_domains::ReporterFn {
    let state = state.clone();
    std::sync::Arc::new(move |message: String| {
        crate::alerts::notify_scheduled_task_failure(&state, CUSTOM_DOMAIN_TASK_NAME, &message);
    })
}

/// The callback that clears an outstanding custom-domain alert.
#[cfg(feature = "acme")]
pub(super) fn make_custom_domain_recovery(
    state: &AppState,
) -> crate::acme::tenant_domains::RecoveryFn {
    let state = state.clone();
    std::sync::Arc::new(move || {
        crate::alerts::notify_scheduled_task_recovered(&state, CUSTOM_DOMAIN_TASK_NAME);
    })
}

/// The scheduled-task name a custom-domain failure alert is keyed on.
#[cfg(feature = "acme")]
pub(super) const CUSTOM_DOMAIN_TASK_NAME: &str = "custom_domain_certificates";

/// The callback that clears an outstanding ACME renewal alert once issuance
/// succeeds again.
#[cfg(feature = "acme")]
pub(super) fn make_acme_alert_recovery(state: &AppState) -> crate::acme::renewal::RecoveryFn {
    let state = state.clone();
    std::sync::Arc::new(move || {
        crate::alerts::notify_scheduled_task_recovered(&state, ACME_RENEWAL_TASK_NAME);
    })
}

/// The no-op ACME reporter used when the `error-reporting` feature is off (failures
/// still log via `tracing`).
#[cfg(all(feature = "acme", not(feature = "error-reporting")))]
pub(super) fn make_acme_reporter() -> crate::acme::renewal::ReporterFn {
    std::sync::Arc::new(|_message: String| {})
}

/// Connection info for a Unix-domain-socket request.
///
/// axum's `into_make_service_with_connect_info::<C>` requires `C:
/// Connected<IncomingStream>`. Unlike TCP there is no peer `SocketAddr` for a
/// Unix socket, so this carries no data — it exists purely to satisfy the
/// connect-info bound on the UDS serve path.
#[cfg(unix)]
#[derive(Clone, Debug)]
pub(super) struct UdsConnectInfo;

#[cfg(unix)]
impl
    axum::extract::connect_info::Connected<
        axum::serve::IncomingStream<'_, tokio::net::UnixListener>,
    > for UdsConnectInfo
{
    fn connect_info(_stream: axum::serve::IncomingStream<'_, tokio::net::UnixListener>) -> Self {
        Self
    }
}

/// The UDS serve path wraps its listener in `StopAcceptingOnShutdown` (see
/// `accept_drain`), so the connect info must be available for the wrapper too.
#[cfg(unix)]
impl
    axum::extract::connect_info::Connected<
        axum::serve::IncomingStream<
            '_,
            crate::accept_drain::StopAcceptingOnShutdown<tokio::net::UnixListener>,
        >,
    > for UdsConnectInfo
{
    fn connect_info(
        _stream: axum::serve::IncomingStream<
            '_,
            crate::accept_drain::StopAcceptingOnShutdown<tokio::net::UnixListener>,
        >,
    ) -> Self {
        Self
    }
}

#[cfg(unix)]
impl
    axum::extract::connect_info::Connected<
        crate::http_server::IncomingStream<
            '_,
            crate::accept_drain::StopAcceptingOnShutdown<tokio::net::UnixListener>,
        >,
    > for UdsConnectInfo
{
    fn connect_info(
        _stream: crate::http_server::IncomingStream<
            '_,
            crate::accept_drain::StopAcceptingOnShutdown<tokio::net::UnixListener>,
        >,
    ) -> Self {
        Self
    }
}
